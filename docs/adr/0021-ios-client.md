# ADR 0021 — Native iOS client: SwiftUI + UniFFI Rust engine + BLE companion

* **Status:** **proposed** (2026-12-15). No iOS code, build or TestFlight build exists. The
  Phase 0 feasibility spike and the owner decisions needed to leave it (§9 items 1–5) must close
  before this becomes accepted scope; no public App Store release before the AGPL/App Store legal
  decision, and no TestFlight distribution before the owner/legal decision permits it. This
  record is numbered 0021 because ADR-0020 is reserved for the WASM app sandbox
  ([ADR 0013 §7](0013-openweb-pages.md#7-deferrals-and-owners),
  [ROADMAP §7](../ROADMAP.md#7-risks-and-open-decisions) item 5).
* **Date:** 2026-12-15
* **Decision record:** MADR-style. Extends [ADR 0006](0006-web-first-clients-tauri-native-android.md)
  (its "iOS — not planned for v0.1" row was v0.1 scoping) and [ADR 0005](0005-companion-radio-architecture.md)
  (companion radio, app-owned identity); reuses [ADR 0004](0004-rust-core-cpp-firmware-golden-vectors.md)
  (one Rust core, mobile via FFI) and [ADR 0007](0007-media-pipeline.md) (Codec2/Opus). It does
  **not** change OMP/1, `protocol/vectors/`, companion framing, the bridge API, the OMPage
  contract, the OMBK1 format, Android or firmware. It moves the planned **Apps & interop** arc
  out of the v1.1 section (and the v1.2 sketch in the dependency diagram) to **v1.3** so the iOS
  client can be **v1.2**; forward-looking cross-references in ADR-0013 and the pages design guides
  are updated to match. The plan lives in
  [ROADMAP §4.4 v1.2](../ROADMAP.md#v12--ios-client-swiftui--uniffi--ble).
* **Related:** [ADR 0005](0005-companion-radio-architecture.md),
  [ADR 0006](0006-web-first-clients-tauri-native-android.md),
  [ADR 0007](0007-media-pipeline.md), [ADR 0008](0008-agpl-3-0-licensing.md),
  [ADR 0013](0013-openweb-pages.md), [ADR 0014](0014-identity-seed-encryption-at-rest.md),
  [ADR 0017](0017-android-firmware-data-safety.md), [ADR 0019](0019-openweb-mirroring.md),
  [COMPANION-API.md](../architecture/COMPANION-API.md), [pages.md](../design/pages.md),
  [identity-backup.md](../design/identity-backup.md), [Android README](../../apps/android/README.md),
  [FFI crate](../../crates/openmesh-ffi/Cargo.toml), [release runbook](../operations/release.md).
* **Prior art:** the Android client (`apps/android`) is the parity reference and the only shipped
  OpenMesh phone client; the web/PWA client in Safari is the zero-cost interim. External facts
  about xtool, Apple accounts, TestFlight, Xcode licensing and the App Store are sourced in §10 and
  were retrieved on 2026-12-15; re-verify them at Phase 0 and before enrollment.

## 1. Context

### 1.1 What exists at v1.1.0

OpenMesh ships a web/PWA client (plus a source-only Tauri desktop shell), a native Android client
with the Rust OMP/1 engine on the phone through UniFFI and a BLE/USB companion link, a bridge, a
CLI, four-board firmware and golden vectors. `crates/openmesh-ffi` is the shared mobile surface:
UniFFI 0.28.3 with `OpenMeshNode` (identity, config, ingest/tick, sends, attachments, retries,
contacts, channels, nodes, stats, state export/import), voice encode/decode, AVIF encoding and the
OMPage verifiers (42 Rust tests). Android generates Kotlin bindings through
`apps/android/scripts/build-ffi.sh`; there is no Swift generation or iOS packaging. The firmware
has the BLE NUS companion compiled into all four boards; a host BLE NUS session (`Ping`/`Pong`,
`Hello`/`HelloAck`) is verified on the T1000-E; BLE advertising/coexistence is verified on the
RAK4631; the other two boards are not yet hardware-brought-up. There is **no iOS app or iOS CI**
in the tree (the only macOS runner in `release.yml` builds the bridge daemon and CLI).

### 1.2 Why a native iOS client, and why now

- **The browser cannot be the phone companion.** Safari has no native Web Bluetooth (caniuse/MDN,
  2026-12-15), and iOS gives a web page no background BLE, no reliable background mesh and no
  notification path without a push service (OpenMesh runs none). The existing web/PWA client
  needs a reachable bridge (loopback by default) and cannot talk to the radio directly. On an
  iPhone it is an interim, not a client.
- **Android proved the architecture.** A standalone phone client with the Rust engine on-device
  and a dumb radio over the companion protocol works; the FFI crate was written for "Android/iOS";
  the voice/image crates are pure Rust; the firmware already speaks the BLE NUS companion API.
  A third UI codebase is a real cost, but the alternative — no iOS client, or a bridge-only app —
  fails the "phone + radio" use case the project is built around.
- **The owner has no Mac.** A conventional Xcode-only workflow is not available locally. xtool
  builds/signs/installs SwiftPM iOS apps from Linux, and GitHub-hosted macOS runners can run
  simulator tests and (with a paid account + legal clearance) TestFlight uploads. This makes an iOS
  plan possible without buying a Mac, subject to the licence and Apple gates in §1.3.
- **Sequencing.** v1.1.0 completes OpenWeb. The iOS client is an independent client deliverable
  that can start now; **Apps & interop** (feeds, forms, WASM apps, NomadNet importer) moves whole
  to **v1.3** — its WASM-app part needs the planned ADR-0020 sandbox before code, while
  feeds/forms/importer do not. The current dependency
  sketch had labelled Apps & interop as v1.2 without a v1.2 section; this ADR makes the order
  explicit (v1.2 iOS → v1.3 Apps & interop).

### 1.3 Constraints and their design responses

| Constraint | Design response |
| --- | --- |
| No Mac for the owner; no local iOS Simulator | SwiftPM-first layout usable by xtool (Linux) and Xcode/`xcodebuild` (macOS CI); simulator/UI tests in GitHub Actions; cloud-Mac rental only for interactive bring-up. |
| Apple's *Xcode and Apple SDKs Agreement* (PDF dated 06/08/2026) says the Apple Software is "authorized only for execution on an Apple-branded product running macOS", prohibits installing/using/running it on non-Apple hardware, and the Apple Developer Program License Agreement §2.6 has a similar restriction. xtool's Linux setup extracts an `Xcode.xip` and installs a Darwin Swift SDK on Linux. | Treat the Linux xtool loop as **conditional on an owner/legal decision** (Phase 0 gate); xtool's docs and author do not resolve it (issue #457). Fallback: macOS CI + TestFlight internal builds or a borrowed/rented Mac; never vendor Xcode or the SDK. |
| iOS has no practical general USB-CDC path; MFi/ExternalAccessory is certification-heavy | BLE NUS is the only radio link; USB serial is out of scope. |
| iOS suspends apps; no Android-style foreground service | Best-effort `bluetooth-central` background mode + Core Bluetooth state preservation/restoration + local notifications + store-and-forward; measured limits and honest copy; no always-on claim. |
| AGPL-3.0-or-later (ADR-0008) and Apple's distribution terms have a long-documented tension (FSF's 2010–2011 analysis says App Store terms conflict with GPL/AGPL). No source specifically addresses AGPL + TestFlight; Apple's Review Guidelines do not mention open-source licences. | No distribution beyond the owner's own device before an owner/legal decision; TestFlight-first with an explicit gate; alternatives recorded; not legal advice. |
| Free Apple ID provisioning is temporary (up to 10 App IDs, 3 devices and 3 apps per device; App IDs, devices and profiles expire after 7 days) and does not include TestFlight; paid membership is USD 99/year | Free personal team only for owner device bring-up; paid program before TestFlight; secrets only in GitHub Actions secrets. |
| Shared engine must stay in Rust; no wire change; Android must keep working | New FFI exports are additive (companion codec, mirror metadata, OMBK1, build plumbing); no OMP/1 or companion-framing change; Android tests stay green. |
| Sensitive data at rest, no cloud, no telemetry | Seed/engine state in Keychain (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`); no accounts/APNs/analytics; notifications never contain media; no secrets in logs. |

### 1.4 Threat model (delta over the bridge/web/Android model)

| Threat | What can go wrong | Required answer |
| --- | --- | --- |
| Identity seed / channel keys at rest | Device loss, backup extraction, logs | Keychain `AfterFirstUnlockThisDeviceOnly` (not migrated to a new device; not iCloud-synced by default), encrypted engine state, no seed/content in logs; the seed and engine state never live in a plain file, and any app-container/iCloud backup policy is a deliberate decision. |
| BLE link trust boundary | Companion API v1 is not mutually authenticated; any local BLE central can send `Tx` frames | Same physical-access boundary as Android/USB ([COMPANION-API §6](../architecture/COMPANION-API.md)); the app and help say so; no remote pairing claim. |
| Untrusted pages / mirrored content | Malicious OMPage text or a mirror impersonating an author | Native renderer only; no HTML/WebView/JS; Rust-core verification; mandatory mirrored-copy label + signed `mirror` provenance; catalog hints never shown as verified. |
| Background data / notifications | Message previews leaking on the lock screen; silent collection | Local notifications only, sender/channel + preview and never media; no cloud/analytics; privacy manifest answers accurate. |
| Optional bridge-over-LAN | Exposed token/HTTP, local-network scanning, ATS exception widening | Off by default and deferred unless the owner opts in; existing token auth; `NSLocalNetworkUsageDescription` + scoped ATS exception only; never bind the bridge publicly. |
| AGPL and Apple terms | Distribution that cannot satisfy the licence | Owner/legal review before any distribution; no public App Store release before the decision; source offer in About and the repository. |
| Supply chain | New Swift dependencies (MapLibre, etc.) or Apple SDK misuse | Licence review + NOTICE for every new dependency; no vendored Xcode/SDK; pin tool versions; CI builds from the checked-in sources. |

## 2. Decision

1. **A native SwiftUI app on the shared Rust engine.** Add `apps/ios/` as a SwiftPM package:
   a thin SwiftUI app target, an `OpenMeshKit` layer (engine actor, BLE transport, store, page
   helpers, media helpers), a prebuilt Rust artifact + generated Swift bindings, and test targets.
   The app is iPhone-first, AGPL-3.0-or-later, has no webview and contains no OMP protocol logic.
   One `OpenMeshNode` per identity lives behind a Swift actor; FFI calls are polled (no callbacks
   into platform code), blocking calls run off the main actor, and a tick loop runs while the app
   is active (Android ticks every 250 ms). Time is always passed in; state export/import and the
   sequence floor are persisted as on Android.
2. **BLE companion is the only radio link.** CoreBluetooth central on the Nordic-UART-like service
   (`6E400001-…`, RX write `6E400002-…`, TX notify `6E400003-…`), scanning filtered on the service
   UUID; the advertised name is shown but must not be required (only T1000-E/RAK4631 currently
   advertise an `OpenMesh …` name). Notifications are enabled on TX before `Hello`; chunking uses
   the negotiated `maximumWriteValueLength`; framing is the existing SLIP + `OM` chunk + CRC-16/
   CCITT-FALSE + CBOR companion protocol. `Hello`/`HelloAck` (`proto`, `max_frame`), `Tx`/`Rx`,
   `ConfigGet`/`ConfigSet`, `Stats`, `Ping`/`Pong`, `Event`, link phases, a 15 s keep-alive, STALE
   after 30 s and manual Retry mirror Android. No USB serial or MFi. The link is not mutually
   authenticated in v1; physical access is the trust boundary.
3. **Share the companion codec through the FFI where the spike proves it.** The codec already
   exists in `openmesh_core::companion`; export it through UniFFI so iOS does not write a third
   SLIP/CBOR implementation. A Swift port of Android's `SlipFraming`/`CborCodec` is the fallback
   only if the export slips, and it must be tested against the core/firmware framing tests.
4. **Identity in the Keychain; OMBK1 only if the shared path exists.** The 32-byte seed comes from
   `SecRandomCopyBytes`; seed and the opaque engine-state export (it contains channel keys) are
   stored encrypted/Keychain-backed with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`
   (readable by background work after first unlock, not migrated to another device), never in
   logs. OMBK1 export/restore lives only in the bridge today and its contract is scoped to the
   bridge identity; bringing it to iOS requires extracting the codec to a shared core/FFI path and
   amending the contract. That is a Phase 2 dependency; if it is not ready, v1.2.0 ships without
   in-app backup and says so, rather than inventing a format.
5. **Local-first store and notifications.** Messages/threads, contacts, channels, nodes, read
   state and page-cache metadata live in a local store (SwiftData on iOS 17+, or SQLite/GRDB if
   the minimum iOS is lower; fixed in Phase 0). Notifications are local `UNUserNotificationCenter`
   notifications (sender/channel + preview, never media; tap opens the thread); no APNs, no cloud
   push, no account, no telemetry. Background delivery is best-effort; store-and-forward is the
   delivery safety net.
6. **Pages are rendered natively and verified by Rust.** A SwiftUI renderer covers the OMPage v1
   block set (no HTML/CSS/JS, external links blocked, explicit image load, callouts); golden
   fixtures replay in Swift tests; cache quotas and private/session-only rules match
   [pages.md](../design/pages.md); flow-C requests/fetch pacing match the Android pipeline; the
   FFI verifies manifests/blocks; mirror provenance drives the mandatory "Mirrored copy" label;
   catalog hints always show **UNVERIFIED HINT** with an explicit Open. The FFI does not expose
   the signed `mirror` map and returns only a page summary, so iOS needs additive FFI fields
   (preferred) or a Swift block-tree/catalog decoder validated against the same fixtures. Page
   image fetch/render stays deferred (the Android gap).
7. **Media, voice and map use shared codecs and platform capture.** Images: platform
   downscale/picker → AVIF through FFI `encode_avif` with an honest labelled fallback. Voice:
   8 kHz mono PCM capture → FFI Codec2 tiny/medium encode/decode; the high tier uses the platform
   codec (Opus/AAC support to verify). Tiers, airtime and duty previews come from the shared
   presets/engine counters, not a new Swift estimate model. The map uses MapLibre Native iOS 7.1
   if it integrates cleanly (BSD-2-Clause; SwiftPM; iOS 15.5+ at research time), otherwise a
   leaner first cut; offline tiles are a bounded Phase 2 decision and are not claimed unless
   implemented. Bridge-over-LAN is optional, off by default, and deferred unless the owner opts
   in; it is not a dependency of the BLE client. If included, it needs
   `NSLocalNetworkUsageDescription`, a scoped ATS exception (iOS 17+ no longer allows IP addresses
   by default: add IP/CIDR entries in `NSExceptionDomains`; `NSAllowsLocalNetworking`; avoid
   `NSAllowsArbitraryLoads`; exact LAN-IP setup is device-tested) and an App Review explanation.
8. **Mac-less workflow: xtool on Linux + GitHub Actions macOS, with a licence gate and a
   fallback.** xtool (MIT; v1.24.0 stable on 2026-10-26, v2.0.0-beta.2 on 2026-11-25 at research
   time; v1.24 is the baseline because v2 is beta, its simulator/hot-reload are macOS-only, and
   its Xcode-project/macOS-app support is new) builds the SwiftPM app with `xtool dev build`/`run`,
   signs and installs/launches on a USB iPhone from Linux, and offers
   `xtool devices`/`install`/`launch`;
   certificates, App IDs and profiles are created automatically (`xtool ds` is list-only).
   `xtool.yml` carries `version` (1), `bundleID`/`orgID`, `product`, `infoPath`,
   `entitlementsPath`, `iconPath`, `resources` and `extensions[]` (v2 beta adds project/scheme).
   Linux needs Swift 6.4, usbmuxd and an `Xcode.xip` from Apple's developer downloads (the current
   xtool docs name Xcode 27.1; size unverified). Known limits: no TestFlight/App Store upload
   (open request #117); Linux has no asset catalogs, App Intents or storyboards; device installs
   get an `XTL-<identity>.` bundle-ID prefix today, including paid accounts (the docs say lifting
   it for paid members is future work); login by password uses private Apple APIs and a
   third-party Anisette service (xtool advises a throwaway Apple ID), while API-key login needs
   the paid program (App Store Connect Team Key with App Manager role). **Apple's *Xcode and Apple
   SDKs Agreement* (PDF dated 06/08/2026) says use is authorized only for execution on an
   Apple-branded product running macOS and prohibits installing/using/running the Apple Software
   or SDKs on non-Apple hardware; the Apple Developer Program License Agreement §2.6 says
   similarly.** The Linux loop is therefore **conditional on an owner/legal decision** (Phase 0
   gate); xtool does not resolve it (issue #457, Swift Forums). GitHub-hosted macOS runners
   (standard runners are free and unlimited on public repositories; public labels at research time
   include `macos-15`, `macos-26`, `xcode-27` with Xcode 27.1 default and `macos-latest`; pin an
   explicit label and Xcode; larger runners are billed) run the simulator tests and the
   archive/sign/upload step. Upload uses Apple's documented route — `xcrun altool --upload-app`
   (still documented on 2026-12-15; part of Xcode, macOS-only) or Transporter with an App Store
   Connect API key/JWT; no pure-Linux upload path is verified. The same sources must build under
   xtool and Xcode/`xcodebuild`. Because xtool v1.24 has no iOS Simulator and cannot upload to
   TestFlight, the simulator tests and the archive/upload step use Xcode/`xcodebuild` on the
   macOS runner, and the App Store/TestFlight build uses the literal bundle ID (xtool-installed
   device builds get the `XTL-…` prefix). The link packaging (staticlib vs XCFramework) and exact
   project format are Phase 0 spikes (UniFFI can generate XCFramework-compatible modulemaps, but
   does not build the XCFramework itself). Cloud-Mac rental is only for interactive bring-up. If the
   xtool/Xcode.xip use is not permitted, the fallback is macOS CI + TestFlight internal builds or
   a borrowed/rented Mac; that moves the paid program and legal decision into Phase 0
   prerequisites, and free-Apple-ID device installs without a Mac are not available.
9. **TestFlight-first distribution, gated on the AGPL/App Store decision.** Free Apple ID
   (personal team) is only for the owner's device bring-up: Apple documents up to 10 App IDs,
   3 devices and 3 apps per device, and App IDs, devices and provisioning profiles expire after
   7 days; it does not include TestFlight. The paid Apple Developer Program (USD 99 per membership
   year at research time) is required for TestFlight and App Store Connect. TestFlight allows up
   to 100 internal App Store Connect testers and 10,000 external testers, up to 100 builds, and
   each build is testable for 90 days; the first build added to an external group goes through
   Beta App Review (the first-build review is not an App Store listing review). Internal testers
   first; external testers after the review. **No distribution beyond the owner's own device —
   TestFlight or App Store — before an owner/legal decision on AGPL-3.0-or-later vs Apple's
   terms**, recorded in this ADR or ADR-0008. FSF's 2010–2011 analysis says App Store terms
   conflict with GPL/AGPL; no source specifically settles AGPL + TestFlight; Apple's Review
   Guidelines do not mention open-source licences. The legal review starts in Phase 0. If public
   App Store listing is not permitted but TestFlight is, the option is TestFlight-only/outside-store;
   if Apple-channel distribution is not permitted at all, the options are outside-store/own-device
   builds or staying web/PWA on iOS; dual-licensing (requires a CLA/commercial decision; ADR-0008
   currently has none) is the alternative if the project wants App Store distribution under
   different terms. A public App Store submission needs the positive decision, the privacy
   manifest, export-compliance answers, the background-mode justification and owner sign-off.
10. **Background BLE is best-effort, not a daemon.** Use `UIBackgroundModes` `bluetooth-central`,
    Core Bluetooth state preservation/restoration (`CBCentralManagerOptionRestoreIdentifierKey`,
    `willRestoreState`), reconnect-on-wake and local notifications. Apple's guidance is roughly
    10 seconds per wake; background scanning is coalesced/slower; apps that use too much
    background time can be throttled or killed, and the system may terminate the app under memory
    pressure. For SwiftUI/scene-based apps `launchOptions` is nil on launch, so persist the
    restore identifier (e.g. `UserDefaults`) and pass it to `CBCentralManager` on every launch.
    Measure lock/background/terminated behaviour on a physical iPhone and document the limits; no
    background timer, no always-on mesh, no cloud push. App Review note: the BLE session is
    user-visible and user-controlled, needs background wake-ups for the companion link and local
    notifications, and returns to suspended state after handling events; guideline 2.5.4 limits
    background services to their intended purposes and does not name BLE specifically. Do not
    declare background modes the app does not use.
11. **Scope, FFI dependencies and non-goals.** v1.2.0 covers Phases 1–3 in ROADMAP (MVP,
    pages/media/map/background delivery, then device QA/TestFlight/compliance); non-goals are
    listed in §5. Required FFI additions are additive only: companion
    codec export, optional signed mirror metadata on `FfiManifestInfo`, OMBK1 export/restore
    (or an explicit deferral), a `staticlib`/iOS build path, and either page block-tree/catalog
    exports or a Swift fallback validated against the same fixtures; an RSSI/SNR `ingest_frame`
    parameter is optional. Swift bindings are a build decision: stay on UniFFI 0.28.3 (with a
    Swift 5 language mode or reviewed wrappers) or upgrade in the Phase 0 spike — 0.28.3
    (2024-11-08) predates the 0.29+ Sendable work and has open Swift 6 strict-concurrency issues
    (#2279, #2458, #2818); current UniFFI is 0.33.0 (2026-11-25). Android's `OpenMeshNode` API
    stays compatible and Android tests stay green. Seed generation and airtime estimates stay
    platform/shared-JSON unless the spike finds a gap. **No OMP/1, companion-framing, bridge-API,
    OMPage or firmware change.**
12. **Acceptance is gated.** This ADR stays **Proposed** until Phase 0 is green and the owner
    answers in §9 are recorded. A failed Phase 0 (including a failed fallback) or a legal "no"
    that also rules out own-device/outside-store distribution is a recorded no-go, not a silent
    slip: do not start v1.2.0; re-scope the roadmap or fall back to the recorded option. An
    Xcode.xip licence "no" selects the fallback branch; a legal "no" on Apple-channel
    distribution selects own-device/outside-store builds or web/PWA.
    Until the app ships, FEATURES/README/user-guide/help keep saying there is no iOS app; the plan
    is linked from ROADMAP and this ADR.

## 3. Alternatives considered

| Option | Why not |
| --- | --- |
| **Web/PWA only in Safari** | No native Web Bluetooth, no background mesh, no notifications without a push service (OpenMesh runs none), and the bridge API is loopback by default; a browser tab cannot be the phone companion. Kept as the zero-cost interim. |
| **Bridge-only iOS client** | Requires a reachable (and, by default, loopback-only) bridge; not a standalone phone client; loses the BLE-companion use case the firmware was built for. |
| **Tauri 2 mobile (reuse the React UI)** | Would share the web UI, but CoreBluetooth background modes, Keychain, notifications and audio capture are still native; Tauri on Android needed vendored runtime patches (ADR-0006), and background BLE is exactly the hard part. |
| **Flutter or React Native** | Cross-platform UI, but BLE background/restoration, Keychain, notifications and audio still need native plugins; adds a third ecosystem and FFI/toolchain integration for one new platform; no repo experience. |
| **Kotlin Multiplatform / Compose Multiplatform** | Reuses Android UI, but iOS CoreBluetooth/background/Keychain still need Swift; Kotlin/Native + Swift interop and Linux build risk; SwiftUI is the simpler native path. |
| **Mac-only Xcode workflow** | The owner has no Mac; buying one or making every build depend on one is the cost this plan exists to avoid. Cloud Mac only for interactive debugging. |
| **App Store-first / no TestFlight** | AGPL/App Store terms are unresolved; a public release before the legal decision risks takedown and licence breach. TestFlight-first gives device QA with a bounded audience. |
| **Cloud push (APNs) for reliability** | Adds a server/account and a cloud dependency that contradicts the local-first design; local notifications + store-and-forward are the honest answer, with the background limits stated. |
| **USB serial / MFi** | iOS has no general USB-CDC path; MFi/ExternalAccessory is certification-heavy; the firmware already exposes BLE NUS. |
| **Wait for Apps & interop first / no iOS** | Apps & interop's WASM part needs the unwritten ADR-0020 and the arc does not depend on iOS; the iOS client can start now, and the web/PWA gap is a current product hole. |
| **Reimplement the engine in Swift** | Duplicates crypto/protocol logic and breaks "one protocol, proven by two implementations"; the FFI exists and Android already proves it. |

## 4. Consequences

**Positive**

- A real native iPhone client for the phone + radio use case, built on the same Rust engine and the
  same companion protocol as Android; no OMP/1 wire change and no vectors touched.
- Android's implementation, tests and gaps are a concrete parity checklist; the FFI already covers
  identity, messaging, media, voice, AVIF and page verification.
- The owner can keep a Linux-first loop (subject to the licence gate), with CI providing the
  simulator and TestFlight path; the app is not blocked on buying a Mac.
- Pages get a third verified renderer under the same schema/fixtures; iOS-native notifications,
  Keychain and accessibility are possible at all.
- TestFlight-first keeps the distribution risk bounded until the AGPL/App Store question is
  answered.

**Negative / risks**

- A third UI codebase (SwiftUI alongside React and Compose) to maintain; parity drifts unless the
  checklist and fixtures are enforced.
- Background BLE on iOS is best-effort; an "always-on" phone mesh/bridge is not available. The
  product must say so.
- The Linux build loop depends on a young tool (xtool) and on an Xcode.xip licence question that
  may force a macOS-CI/cloud-Mac fallback; no local simulator.
- The AGPL/App Store legal question can block public distribution; TestFlight itself needs the
  legal answer and the paid program.
- New FFI/contract work (companion codec, mirror metadata, OMBK1 extraction, page/catalog parsing)
  plus iOS packaging and Swift concurrency are real effort, not free reuse.
- Apple's review (background modes, privacy manifest, export compliance), provisioning expiry and
  the lack of a local simulator add calendar risk; estimates are high-uncertainty guesses.
- The FFI README is stale (v0.1.0 text) and Android lacks OMBK1 despite some copy; neither is fixed
  by this ADR and neither should be used as evidence for iOS scope.

## 5. Non-goals

- A public App Store release before the AGPL/App Store legal decision; any App Store submission
  without owner sign-off.
- USB serial / MFi (`ExternalAccessory`); USB-CDC companion links.
- watchOS, widgets/Live Activities and iPad-optimised layouts in the first release.
- Cloud push/APNs, accounts, cloud backup, multi-device identity sync, analytics or telemetry.
- Android, bridge, firmware or protocol changes; OMP/2; feeds/forms/declarative actions/WASM apps
  (v1.3, ADR-0020); remote code in pages; page image fetch/render; passive page serving; a bridge
  REST client (unless the optional LAN mode is chosen).
- An always-on background guarantee; background BLE is best-effort and documented as such.
- A full WCAG audit claim; the first release does accessibility basics (VoiceOver, Dynamic Type,
  contrast, targets, reduce motion) and an owner pass.
- Reimplementing the OMP engine, companion protocol or OMBK1 format in Swift.

## 6. Compliance and documentation

- **Protocol.** No OMP/1 frame, header, crypto domain, TTL, ARQ or vector change. The companion
  API framing/handshake is reused unchanged; NUS UUIDs/scan/MTU details currently live in Android
  and firmware code (pinning them in COMPANION-API is a small follow-up). `protocol/vectors/` must
  stay byte-identical; firmware host tests and Android JVM tests stay green.
- **Crypto and keys.** No new primitive. The seed never leaves the device except through an OMBK1
  backup the user explicitly exports; Keychain class `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`;
  engine state (channel keys) encrypted at rest; no secrets in logs; notifications never contain
  media. OMBK1 remains gated on its existing external review and a contract amendment if it ships
  on iOS.
- **Licensing.** iOS code and the SwiftPM package are AGPL-3.0-or-later like the rest of the tree
  ([ADR 0008](0008-agpl-3-0-licensing.md)); new Swift dependencies (e.g. MapLibre, BSD) are
  licence-reviewed and recorded in `NOTICE`; xtool is an MIT-licensed build tool, not linked into
  the app; Apple's Xcode/SDK is not vendored; the App Store/TestFlight legal question is the
  owner's, not resolved here; the About screen carries the licence and source offer.
- **Privacy and Apple requirements.** Local-first, no accounts/telemetry; `PrivacyInfo.xcprivacy`
  with accurate data-use answers, including any required-reason APIs (e.g. UserDefaults) and any
  listed third-party SDKs; every TestFlight/App Store submission asks export-compliance questions
  (`ITSAppUsesNonExemptEncryption` can streamline it) — whether OMP's custom
  XChaCha20-Poly1305/Ed25519/X25519/HKDF stack is exempt is an owner/legal determination, and
  "open source" is not an exemption on Apple's page; usage strings for Bluetooth, camera and
  microphone (and local network/ATS only if LAN mode is enabled: `NSLocalNetworkUsageDescription`
  + scoped `NSExceptionDomains`/`NSAllowsLocalNetworking`, no `NSAllowsArbitraryLoads`); ATS stays
  default otherwise; no background location; `UIBackgroundModes: bluetooth-central` justified in
  the review notes under guideline 2.5.4 (which does not name BLE specifically); privacy answers
  and the App Privacy disclosure kept accurate.
- **UX and help.** [ux-help-system.md](../design/ux-help-system.md) applies: plain language,
  trade-offs, airtime labels, honest background limits, no dead ends. The bundled help corpus is
  the single source; it still says "no iOS app" and is updated at ship time together with
  `content/help/index.json` (metadata exact), FEATURES, README, user-guide and the release runbook.
  Accessibility basics are verified in Phase 2/3 (VoiceOver, Dynamic Type, contrast, targets).
- **Documentation and CI.** This ADR and ROADMAP v1.2 record what is planned, verified, spiked
  and deferred; the planned Phase 0 note (`docs/research/ios-feasibility.md`) will record the
  spike results.
  `check_docs`, `check_help`, `check_versions`, `check_openapi`, Android/Firmware CI and the vector
  drift check stay green. The release runbook currently has no iOS job, asset or signing section;
  adding them is ship-time work, along with any `check_versions.py` surface for the app version.

## 7. Deferrals and owners

| Deferred decision | Milestone | Owner record |
| --- | --- | --- |
| Phase 0 feasibility spike (Rust link, xtool, BLE, macOS CI) | v1.2 Phase 0 | Owner + agents; results in a dated research note |
| Xcode.xip / Apple SDK licence review | v1.2 Phase 0 | Owner/legal; gates the Linux xtool loop |
| AGPL/App Store/TestFlight legal decision | before any distribution beyond the owner's device | Owner/legal; recorded here or in ADR-0008 |
| Apple Developer Program enrollment | before TestFlight (earlier if xtool fallback is needed) | Owner |
| Minimum iOS version / store choice | v1.2 Phase 0 | Owner; affects SwiftData vs SQLite, MapLibre, device coverage |
| Bridge-over-LAN in v1 | v1.2 Phase 0/1 | Owner; default deferred |
| OMBK1 in-app backup | v1.2 Phase 2 if the shared FFI path lands, else deferred | FFI/bridge owner; identity-backup contract scope + external review |
| FFI additions: companion codec, mirror metadata, page block-tree/catalog, optional RSSI/SNR | before/during v1.2 Phase 1–2 | FFI/Android owner; additive, Android tests stay green |
| Page image fetch/render, passive page serving, bridge REST client | after v1.2 | Separate feature; parity with the Android gaps |
| Feeds, forms, WASM apps, NomadNet importer, Matrix/email connectors | v1.3 | Apps & interop; ADR-0020 first |
| watchOS, USB/MFi, cloud push, multi-device sync | not planned | — |
| External review of OMBK1/mirroring | existing gates, unchanged | Owner/external |

## 8. Validation plan

- **Phase 0 spikes:** Rust `aarch64-apple-ios` build/link + Swift bindings (staticlib vs
  XCFramework; UniFFI 0.28.3 Swift 6 strict-concurrency build, and whether an upgrade is needed);
  xtool `dev build` → free-ID install → launch on a physical iPhone, or the recorded fallback if
  the Xcode.xip licence review says no; CoreBluetooth NUS connect + `Hello`/`HelloAck` + one
  `Tx`/`Rx` frame round-trip with a radio; macOS CI simulator test, archive path and TestFlight
  upload route (paid account). Record measured results, versions and go/no-go.
- **Unit/integration tests:** Swift tests for the engine actor/bridge, store/migrations, companion
  framing state machine (recorded/golden companion frames), golden OMPage fixture replay, mirror
  label rules, catalog merge/expiry, media helpers; Rust tests for every new FFI export
  (`cargo test -p openmesh-ffi`); Android JVM suite and firmware host tests stay green; no live
  radio or public network in the default CI suite. Simulator tests run on the macOS job; no local
  simulator on Linux is assumed.
- **Hardware QA:** physical iPhones (minimum + current iOS), T1000-E and RAK4631 first (the
  RAK4631 BLE session is not yet exercised), Seeed Solar P1/Heltec if they are release targets;
  BLE range/throughput/chunking, reconnect after radio reboot/reflash, lock/background/terminated
  notifications (including the persisted restore identifier and wake-window behaviour against
  Apple's ~10 s guidance), battery/airtime, message/page/media round-trips, interop with
  Android/web peers. A dated field-QA report with measured numbers and limitations, like the
  existing field-QA plan.
- **Distribution/compliance QA:** TestFlight internal first, external only after the first-build
  Beta App Review and the legal decision; privacy manifest (required-reason APIs/SDKs),
  export-compliance answers (crypto classification is an owner/legal determination), App Review
  notes for background BLE (2.5.4, user-visible session, no cloud/account), ATS/local-network
  device test only if LAN mode is in; screenshots from the real app; 90-day TestFlight build
  expiry and re-sign steps documented.
- **Not testable here:** no Mac, no iPhone, no radio and no paid Apple account are available on the
  agent host; xtool/Apple/TestFlight/AGPL facts are documented from external sources and marked
  for re-verification; the BLE session is proven only on the T1000-E, and iPhone-side BLE is a
  Phase 0 spike.

## 9. Owner decisions (open; proposed — not confirmed)

1. **Distribution and AGPL.** Confirm TestFlight-first gated on the owner/legal review of
   AGPL-3.0-or-later vs Apple's TestFlight/App Store terms (the review covers TestFlight as well
   as the App Store; no distribution beyond the owner's own device before it is recorded); no
   public App Store submission before a written decision. FSF's 2010–2011 analysis says App Store
   terms conflict with GPL/AGPL; no
   source specifically settles AGPL + TestFlight; Apple's Review Guidelines do not mention
   open-source licences; this is not legal advice. Recommended: keep AGPL, start the legal review
   in Phase 0, use TestFlight internal testers for device QA only after the decision, and decide on
   a public listing only after review. If public App Store listing is not permitted but TestFlight
   is: TestFlight-only/outside-store; if Apple-channel distribution is not permitted at all:
   outside-store/own-device builds or web/PWA; dual-licence (needs a CLA/commercial decision;
   ADR-0008 has none today) is the alternative if App Store distribution is wanted under
   different terms.
2. **Xcode.xip / Apple SDK licence.** Decide whether xtool's Linux extraction/use of `Xcode.xip`
   and the Darwin Swift SDK is acceptable under Apple's *Xcode and Apple SDKs Agreement* (execution
   only on Apple-branded products running macOS; no installing/using/running the Apple Software or
   SDKs on non-Apple hardware; DPLA §2.6 similar) — see issue #457 and the Swift Forums thread.
   Recommended: obtain legal advice before the Phase 0 device spike; if negative, accept the
   macOS-CI/TestFlight/cloud-Mac fallback and its earlier paid-program/legal prerequisites.
3. **Apple Developer Program timing.** Free personal team for bring-up (10 App IDs, 3 devices,
   3 apps/device, 7-day expiry, no TestFlight) vs paid enrollment (USD 99/year; required for
   TestFlight; profiles typically ≤1 year per TN3125). Recommended: use the free personal team only
   if the xtool path is cleared; enroll in the paid program before TestFlight (before Phase 3; in
   Phase 0/1 if the xtool fallback is chosen). Decide who owns the account, 2FA and the App Store
   Connect Team Key.
4. **Minimum iOS version and store.** Choose the minimum supported iOS and the local store
   together: SwiftData requires iOS 17+; MapLibre Native iOS 7.1 requires iOS 15.5+; SQLite/GRDB
   allows a lower floor; Swift 6 is not tied to an iOS minimum in any Apple source found.
   Recommended: decide in Phase 0 from the test devices and the stack fit; do not promise a
   version before the spike.
5. **Bridge-over-LAN in v1.** Recommended: defer (BLE-first; the bridge API is loopback-only by
   default and LAN binding is documented as unsafe; local-network permission + scoped ATS
   exception + App Review add surface; iOS 17+ IP-address ATS needs runtime testing). If wanted,
   scope it as an opt-in Phase 2 slice.
6. **OMBK1 in the first release.** Recommended: include only if the shared core/FFI extraction and
   the identity-backup contract amendment land in Phase 2; otherwise ship without it and state
   that clearly (it is bridge-only today and not externally reviewed).
7. **App identity.** App name, bundle ID, icon (PNG, ideally 1024×1024), team ID, App Store
   Connect record; xtool-installed device builds get an `XTL-<identity>.` prefix today (including
   paid accounts), while the CI/Xcode-built App Store/TestFlight build uses the literal bundle ID.
8. **Hardware and testers.** Test iPhone(s)/iOS versions, BLE board(s) (T1000-E verified; RAK4631
   session open; Seeed/Heltec not brought up), second radio/peer, TestFlight internal (up to 100)
   / external (up to 10,000; first external build goes to Beta App Review) tester list, field-QA
   budget.
9. **Export-compliance classification.** Decide (owner/legal or a qualified adviser) whether OMP's
   custom XChaCha20-Poly1305/Ed25519/X25519/HKDF stack is exempt; every TestFlight/App Store
   submission asks the export questions, and "open source" is not an exemption on Apple's page.
10. **Acceptance.** Accept this ADR after Phase 0 + answers 1–5 (the decisions needed to leave
    Phase 0), or reject/re-scope (the iOS answer stays web/PWA and v1.2 is re-planned); items 6–9
    are recorded before the first external TestFlight or App Store submission. A no-go is
    recorded, not silently dropped.

## 10. References (retrieved 2026-12-15; re-verify at Phase 0 and before enrollment/upload)

- **xtool:** repository <https://github.com/xtool-org/xtool>; licence
  <https://github.com/xtool-org/xtool/blob/main/LICENSE.md>; Linux install
  <https://github.com/xtool-org/xtool/blob/main/Documentation/xtool.docc/Installation-Linux.md>
  (Swift 6.4, usbmuxd, Xcode 27.1 xip, login modes); app-structure/config guide
  <https://github.com/xtool-org/xtool/blob/main/Documentation/xtool.docc/Control.md> (bundle-ID
  prefix, `xtool.yml`, icon/Info.plist/entitlements); releases
  <https://github.com/xtool-org/xtool/releases/tag/1.24.0> and
  <https://github.com/xtool-org/xtool/releases/tag/2.0.0-beta.2>; v2 work
  <https://github.com/xtool-org/xtool/pull/449>; no upload
  <https://github.com/xtool-org/xtool/issues/117>; Linux SDK-legality discussion
  <https://github.com/xtool-org/xtool/issues/457> and Swift Forums
  <https://forums.swift.org/t/xtool-cross-platform-xcode-replacement-build-ios-apps-on-linux-and-more/79803/3>.
- **Apple — Xcode/SDK terms:** *Xcode and Apple SDKs Agreement* (PDF dated 06/08/2026),
  <https://www.apple.com/legal/sla/docs/xcode.pdf> (linked from
  <https://developer.apple.com/support/terms/>): "USE OF APPLE SOFTWARE IS GOVERNED BY THIS
  AGREEMENT AND IS AUTHORIZED ONLY FOR EXECUTION ON AN APPLE-BRANDED PRODUCT RUNNING MACOS. ANY
  OTHER DOWNLOAD OR USE OF APPLE SOFTWARE IS NOT AUTHORIZED AND IS IN BREACH OF THIS AGREEMENT";
  §2.7 prohibits installing/using/running the Apple Software on any non-Apple-branded computer.
  Apple Developer Program License Agreement §2.6 has a similar SDK restriction:
  <https://developer.apple.com/support/downloads/terms/apple-developer-program/Apple-Developer-Program-License-Agreement-English.pdf>.
- **Apple — accounts and distribution:** Apple Developer Program membership (USD 99 per membership
  year), <https://developer.apple.com/programs/whats-included/> and
  <https://developer.apple.com/programs/enroll/>; personal-team limits (10 App IDs, 3 devices and
  3 apps per device; App IDs, devices and profiles expire after 7 days),
  <https://developer.apple.com/help/account/basics/about-your-developer-account>; provisioning
  profile validity (TN3125),
  <https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles>.
- **Apple — TestFlight and uploads:** TestFlight overview (paid membership; up to 100 internal
  App Store Connect testers and 10,000 external testers; up to 100 builds; 90-day build life; the
  first build added to an external group goes to Beta App Review),
  <https://developer.apple.com/help/app-store-connect/test-a-beta-version/testflight-overview>;
  Upload builds (`xcrun altool --upload-app` still documented 2026-12-15; Xcode/altool/Transporter
  are macOS; App Store Connect API/JWT; no verified pure-Linux route),
  <https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds/>.
- **Apple — background BLE and review:** Configuring background execution modes
  (`bluetooth-central`), <https://developer.apple.com/documentation/xcode/configuring-background-execution-modes>;
  `UIBackgroundModes`, <https://developer.apple.com/documentation/bundleresources/information-property-list/uibackgroundmodes>;
  Core Bluetooth background processing (archived guide: ~10 s wake guidance, throttled scanning,
  "can't run forever", state preservation/restoration),
  <https://developer.apple.com/library/archive/documentation/NetworkingInternetWeb/Conceptual/CoreBluetooth_concepts/CoreBluetoothBackgroundProcessingForIOSApps/PerformingTasksWhileYourAppIsInTheBackground.html>;
  `CBCentralManagerOptionRestoreIdentifierKey` (scene-based apps: `launchOptions` is nil; persist
  the UID and pass it to `init`), <https://developer.apple.com/documentation/corebluetooth/cbcentralmanageroptionrestoreidentifierkey>;
  `centralManager(_:willRestoreState:)`,
  <https://developer.apple.com/documentation/corebluetooth/cbcentralmanagerdelegate/centralmanager(_:willrestorestate:)>;
  App Review Guidelines (2.5.4 background services; not BLE-specific),
  <https://developer.apple.com/app-store/review/guidelines/>.
- **Apple — privacy, security, keys, ATS:** Keychain
  `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` ("recommended for items that need to be
  accessed by background applications"; does not migrate to a new device),
  <https://developer.apple.com/documentation/security/ksecattraccessibleafterfirstunlockthisdeviceonly>
  and <https://developer.apple.com/documentation/security/restricting-keychain-item-accessibility>;
  privacy manifest
  <https://developer.apple.com/documentation/bundleresources/adding-a-privacy-manifest-to-your-app-or-third-party-sdk>
  and required-reason APIs
  <https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api>;
  encryption export compliance
  <https://developer.apple.com/documentation/security/complying-with-encryption-export-regulations>
  and `ITSAppUsesNonExemptEncryption`
  <https://developer.apple.com/documentation/bundleresources/information-property-list/itsappusesnonexemptencryption>;
  usage strings
  `NSBluetoothAlwaysUsageDescription`/`NSLocalNetworkUsageDescription`/`NSCameraUsageDescription`/`NSMicrophoneUsageDescription`
  under <https://developer.apple.com/documentation/bundleresources/information-property-list>;
  `NSAllowsLocalNetworking` (iOS 17+ IP addresses no longer allowed by default),
  <https://developer.apple.com/documentation/bundleresources/information-property-list/nsapptransportsecurity/nsallowslocalnetworking>
  and `NSAllowsArbitraryLoads`
  <https://developer.apple.com/documentation/bundleresources/information-property-list/nsapptransportsecurity/nsallowsarbitraryloads>.
- **AGPL / App Store:** AGPLv3 text (especially §6 installation information, §10 no further
  restrictions, §13 network source offer), <https://www.gnu.org/licenses/agpl-3.0.en.html>; FSF,
  "More about the App Store GPL Enforcement" (2010; says the analysis applies to all GPL and AGPL
  versions) <https://www.fsf.org/blogs/licensing/more-about-the-app-store-gpl-enforcement>,
  "GPL Enforcement in Apple's App Store" <https://www.fsf.org/news/2010-05-app-store-compliance>,
  and "VLC developer takes a stand against DRM enforcement in Apple's App Store"
  <https://www.fsf.org/blogs/licensing/vlc-enforcement>; Apple Media Services Terms and
  Conditions, <https://www.apple.com/legal/internet-services/itunes/us/terms.html>; App Review
  Guidelines (no GPL/AGPL mention), <https://developer.apple.com/app-store/review/guidelines/>.
  No source specifically addresses AGPL + TestFlight; this is a legal question, not legal advice;
  ADR-0008 records the project's AGPL choice.
- **GitHub Actions:** standard GitHub-hosted runners are free and unlimited on public
  repositories; larger runners are billed,
  <https://docs.github.com/en/billing/concepts/product-billing/github-actions>; hosted runner
  reference <https://docs.github.com/en/actions/reference/runners/github-hosted-runners>; public
  macOS images and Xcode versions (e.g. `macos-15`, `macos-26`, `xcode-27` with Xcode 27.1 default
  at research time), <https://github.com/actions/runner-images>; secrets,
  <https://docs.github.com/en/actions/how-tos/write-workflows/choose-what-workflows-do/use-secrets>.
- **Web platform:** MDN Web Bluetooth API (limited availability, not Baseline),
  <https://developer.mozilla.org/en-US/docs/Web/API/Web_Bluetooth_API>; caniuse Web Bluetooth (no
  native iOS/iPadOS support; third-party extension polyfills only), <https://caniuse.com/web-bluetooth>.
- **UniFFI:** 0.28.3 changelog
  <https://github.com/mozilla/uniffi-rs/blob/v0.28.3/CHANGELOG.md>; current changelog (0.29+
  Sendable work; 0.33.0 at research time) <https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md>;
  Swift overview <https://mozilla.github.io/uniffi-rs/latest/swift/overview.html>;
  `uniffi-bindgen-swift` <https://mozilla.github.io/uniffi-rs/latest/swift/uniffi-bindgen-swift.html>;
  Swift 6 strict-concurrency issues <https://github.com/mozilla/uniffi-rs/issues/2279>,
  <https://github.com/mozilla/uniffi-rs/issues/2458>, <https://github.com/mozilla/uniffi-rs/issues/2818>.
- **MapLibre Native iOS:** repository <https://github.com/maplibre/maplibre-native>; iOS release
  ios-v7.1.0 <https://github.com/maplibre/maplibre-native/releases/tag/ios-v7.1.0>; SwiftPM
  distribution <https://github.com/maplibre/maplibre-gl-native-distribution>; getting started
  <https://github.com/maplibre/maplibre-native/blob/main/platform/ios/MapLibre.docc/GettingStarted.md>;
  licence BSD-2-Clause <https://github.com/maplibre/maplibre-native/blob/main/LICENSE.md>;
  SwiftData (iOS 17+) <https://developer.apple.com/documentation/swiftdata>.
