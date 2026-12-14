# ADR 0013 — OpenWeb pages: OMPage v1, signed content-addressed sites on existing resources

* **Status:** **proposed** (v0.8) — implementation contract for
  [docs/design/pages.md](../design/pages.md); owner sign-off pending
* **Date:** 2026-12-13
* **Decision record:** MADR-style; referenced from
  [ROADMAP §4](../ROADMAP.md#4-next-openweb--pages-over-the-mesh-v08--v11),
  [PROTOCOL.md §9](../architecture/PROTOCOL.md#9-resources-images-voice-notes-long-text) (reused
  unchanged) and [ARCHITECTURE.md](../architecture/ARCHITECTURE.md) (suggested row: "OpenWeb pages
  | declarative signed page bundles on existing resources | ADR 0013")
* **Related:** [ADR-0001](0001-own-protocol-vs-reticulum.md) (own protocol, interop by bridge),
  [ADR-0004](0004-rust-core-cpp-firmware-golden-vectors.md) (golden-vector discipline),
  [ADR-0006](0006-web-first-clients-tauri-native-android.md) (clients and renderers),
  [ADR-0007](0007-media-pipeline.md) (attachment/media precedent),
  [ADR-0009](0009-backbone-mode.md) (backbone, future mirroring),
  [ADR-0010](0010-ai-native-and-beginner-ux.md) (beginner UX, one help corpus, audit),
  [ADR-0014](0014-identity-seed-encryption-at-rest.md) (key material at rest)
* **Prior art:** [NomadNet bridge research §6](../research/nomadnet-bridge.md#6-nomadnet-page-and-file-proxy)
  (Micron page model, gateway fetch flow) — a model to relate to, not code to copy

## 1. Context

v0.7.2 ships text, tiered images, tiny voice, store-and-forward, a backbone and remote operations.
The next product arc in [ROADMAP §4](../ROADMAP.md#4-next-openweb--pages-over-the-mesh-v08--v11) is
**OpenWeb**: mesh-native sites, published once, read from a cache, without streaming a web page
over LoRa.

Three facts constrain any design:

1. **Airtime is the product.** A frame carries 240 bytes of payload
   ([PROTOCOL §4](../architecture/PROTOCOL.md#4-frame-format)); resources chunk at 180 bytes
   ([PROTOCOL §9.2](../architecture/PROTOCOL.md#92-chunks)); at `MEDIUM_FAST` a full frame costs
   611 ms and a 5 KiB image ≈ 18 s
   ([PROTOCOL §9.4](../architecture/PROTOCOL.md#94-size-policy),
   [Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes)). A 100 KiB HTML page is
   ≈ 5 min 50 s of channel airtime and ≈ 58 min of wall clock under `EU868`'s 10 % duty cap
   (computed with `openmesh-cli airtime`; see [pages.md §6.4](../design/pages.md#64-airtime-computed-estimates-and-the-honest-restatement)).
2. **No remote code by default.** The roadmap explicitly refuses "browsing the regular web over
   LoRa or running arbitrary remote JavaScript by default"
   ([ROADMAP §3](../ROADMAP.md#3-north-star-and-non-goals)), for airtime *and* XSS/sandbox reasons.
3. **The wire is frozen by its vectors.** The project proves OMP/1 with Rust and C++ firmware
   replaying `protocol/vectors/` byte-for-byte ([ADR-0004](0004-rust-core-cpp-firmware-golden-vectors.md)).
   Any page feature that changes a frame, a `ResourceKind` or a resource-manifest field would
   require a spec edit, regenerated vectors, a `PROTO_VERSION` migration note and a firmware
   conformance change. Pages do not need any of that: the resource path already carries opaque
   bytes with a MIME type ([`services.rs:478-509`](../../crates/openmesh-core/src/services.rs),
   [PROTOCOL §9.1](../architecture/PROTOCOL.md#91-manifest)).

Existing primitives that solve most of the problem if reused rather than replaced:

* **Resources/ARQ** — chunking, selective repeat, retransmission, duty-paced sending
  ([PROTOCOL §9.2/§9.3](../architecture/PROTOCOL.md#92-chunks)).
* **Size policy and pacing** — per-profile attachment caps and duty-aware pacing hints
  ([`util.rs:229-286`](../../crates/openmesh-core/src/util.rs)).
* **Ed25519 + SHA-256** — signing and content addressing with no new dependency
  ([`crypto.rs:103-173`](../../crates/openmesh-core/src/crypto.rs)).
* **Bridge attachment storage** — content-addressed, deduplicated, atomic temp+rename store
  ([`attachments.rs:155-211`](../../crates/openmesh-bridge/src/attachments.rs)) to model the page
  store on.
* **The Public Mesh channel** — a deliberately public channel with a published PSK
  ([`public_channel.rs:1-34`](../../crates/openmesh-core/src/public_channel.rs)), the natural bus
  for public sites.

The closest prior art is NomadNet/Micron, already analysed for the Reticulum bridge
([research §6.2](../research/nomadnet-bridge.md#62-structured-page-model)): a line-oriented markup
parsed by a gateway into a flat block model (`heading`, `text` with spans, `link`, `bullets`,
`rule`, `literal`) that both clients render, with unknown constructs rendered rather than fatal.
OMPage keeps that model's shape and forward-compatibility rule but adds the properties an
untrusted mesh needs: native block types instead of terminal markup, a signed manifest, per-block
SHA-256 addressing, and no gateway (the renderer is the client).

The readiness audit for v0.8 found **no pages scaffolding** in the tree: no `pages` module, no
page REST routes, no renderer, and only roadmap intent. So this ADR has to fix the contract before
any code exists, including the two decisions that are hard to change later: the page schema and the
site-key/address format.

## 2. Decision

1. **Declarative OMPage v1, no remote code.** A page is a versioned, flat list of blocks —
   `heading`, `paragraph`, `list`, `quote`, `code`, `table`, `image` (reference; v0.9 delivery),
   `link`, `divider`, `callout` — with hard text/size limits, UTF-8 text, no HTML/CSS/JS, no
   iframes, no `data:`/`blob:`/`javascript:` URLs, no forms/actions, and no automatic fetching.
   Renderers map blocks to native components; page text is never markup. The normative schema,
   limits and JSON↔canonical-CBOR mapping are in
   [pages.md §4](../design/pages.md#4-ompage-v1-document). Unknown block types are skipped with a
   placeholder and counted; an unknown *format* version is refused ("update the app"), mirroring
   `PROTOCOL §16`'s unknown-key rule.
2. **Transport is the existing resource path; no wire change.** Every page document and asset is
   an ordinary attachment resource: `ResourceKind::Attachment` + a page MIME
   (`application/openmesh-page+cbor`, `application/openmesh-page+json`,
   `application/openmesh-page-manifest+cbor`). **No `ResourceKind::Page`** is added: that would
   edit PROTOCOL §9.1, change the resource vectors and force a firmware conformance change for no
   airtime or safety gain. MIME routing and storage are app/bridge behaviour; frames, AAD, chunking
   and ARQ are untouched. Pacing, retries and receiver memory guards
   (`MAX_RESOURCE_BYTES = 256 KiB`, [`engine.rs:139-141`](../../crates/openmesh-core/src/engine.rs))
   apply as they do to media.
3. **Sites are signed and content-addressed.** A site is identified by a **full 32-byte Ed25519
   public key** (64 lowercase hex characters) carried in the address. Its manifest is a canonical
   CBOR body listing the key, a monotonic `version`, the index path and each page path → block
   hash/size, plus a signature envelope (body byte string + Ed25519 signature). Block ids are
   `SHA-256(block bytes)`; the manifest signature is
   `Ed25519(site_sk, "openmesh/v1/page-manifest" || SHA-256(body_bytes))`. The new domain string is
   specified by this ADR (the required spec + decision for a new domain). A full key in the
   address (rather than a 16-byte fingerprint) is chosen so cached and offline content verifies
   against the address with no extra fetch; the address is not on-air data, so truncating it buys
   no airtime, would weaken the anchor to a 128-bit fingerprint (2^64 birthday bound), and would
   require an extra manifest round trip (rationale and the rejected alternative in
   [pages.md §5.1](../design/pages.md#51-site-key-format-full-32-byte-ed25519-public-key)).
4. **Version and downgrade rules are mandatory.** A client keeps the highest verified version per
   site key and refuses rollbacks; an equal version with different body bytes is treated as
   equivocation and neither copy overwrites the other; a bad signature, wrong site key or block
   hash mismatch is rejected, never "displayed unverified". First-contact trust is TOFU; a replayed
   old-but-valid manifest is indistinguishable from the real site on first contact, so
   `updated_ms` is displayed as an author claim, not as freshness proof
   ([pages.md §5.4](../design/pages.md#54-tamper-version-and-downgrade-rules)).
5. **Distribution and fetch use existing messages and resources, explicitly.** Publish is a push
   of the manifest and blocks as attachment resources to a known bridge (the same path media uses
   today). Pull is an explicit request from one node to another: a direct `control` `AppMessage`
   with `"OM/page/1 root <site-key>"` / `"OM/page/1 block <block-id>"`, answered by a normal direct
   attachment resource. `MessageKind::Control` already exists in the app-message schema
   ([`services.rs:402-415`](../../crates/openmesh-core/src/services.rs)); this is an application
   convention, not a frame change. Servers answer only for blocks they already have, never proxy,
   never crawl, and rate-limit; clients fetch only on explicit user action, one outstanding request
   per site. Bridges hide `control` chatter from the chat stream. Flow C (pull) is gated on owner
   sign-off; disabling it makes v0.8 push-only without a schema change.
6. **Airtime is stated honestly, not rounded.** The index document target is ≤ 2 KiB; a first
   paint is the manifest plus the index, budgeted at ≤ 3.5 KiB (computed ≈ 13.4 s at the typical
   ≈ 3 KiB with a root response, ≤ 15 s at the 3.5 KiB hard cap, ≈ 17 s with two pulls; channel
   airtime at `MEDIUM_FAST`, before retries and duty pacing). The 8–16 KiB site-bundle target is
   a *size* target, not a load-time target: 8 KiB is
   ≈ 30.6 s and 16 KiB ≈ 58.7 s at `MEDIUM_FAST` (computed, conservative upper bounds), and
   `EU868`'s 10 % duty cap stretches wall clock ×10. Bundle prefetch is therefore explicit and
   opt-in, never background. Full-page HTML streaming is rejected as an alternative on the same
   numbers. This restates ROADMAP §4.3's "< 10 s" as applying to the index document, and flags the
   wording for owner sign-off.
7. **The v0.8 durable cache is bridge-only and explicit.** The bridge stores manifests and blocks
   content-addressed with LRU quotas, and never caches on its own: no crawling, no prefetch, no
   mirroring. Repeaters do not cache pages in v0.8; opt-in repeater/room-server caching with flash
   quotas is v0.9. **Private pages are never cached silently**: blocks from any channel other
   than the Public Mesh, or from direct messages, stay in memory for the session unless the
   operator opts in (`pages.cache_private=false` default), and factory reset clears the page store.
   Quota defaults (64 MiB global, 1 MiB per site, LRU, 1 024 sites) are proposed choices, not
   measurements, and need owner sign-off; per-board-class numbers wait for v0.9 and hardware data.
8. **One schema, one reference renderer, shared golden fixtures.** Web is the reference renderer in
   v0.8; Android and TUI must render the same *semantic tree* from the same fixtures, not
   re-implement the format. Golden page fixtures live under `content/pages/`, never under
   `protocol/vectors/` (which is the OMP/1 byte contract and must stay byte-identical). Fixture
   regeneration is a reviewed operation, like vector regeneration but in its own directory.
9. **Addressing is in-app and explicit.** `om://<site-key>/<page>` with a validated path grammar;
   no `http(s)` in the address bar, no `<script>`/HTML host, no OS protocol handler in v0.8. A link
   opens only on explicit confirmation; pages are never auto-fetched. Provenance UI states what
   "verified" means (signed by this key, not "safe"), the short key form is display-only, and
   errors/empty states follow the no-dead-end and beginner-copy rules of
   [ux-help-system.md](../design/ux-help-system.md).
10. **Governance.** Any change to the OMPage block set, limits, canonical encoding or signing
    payload requires a new manifest/format `v` and either an amendment to this ADR or a successor
    ADR, plus updated fixtures. Adding a page block type is additive within v1 only if existing
    renderers can skip it; changing an existing block's meaning is a `v` bump. No page feature may
    change `protocol/vectors/` without going through the normal protocol process
    ([ADR-0004](0004-rust-core-cpp-firmware-golden-vectors.md)).

## 3. Alternatives considered

| Option | Why not |
| --- | --- |
| **Stream HTML/CSS/JS (or an SPA) per page** | A 100 KiB page is ≈ 5 min 50 s of airtime and ≈ 58 min wall clock at 10 % duty (computed); it also executes remote code, the exact thing the roadmap refuses. Caching an app shell once still needs a JS/WASM sandbox and a large first load, so it stays a v1.1 decision, not the v0.8 page model. |
| **Micron/NomadNet passthrough or markup reuse** | Line markup targets 40/80-column terminals; it has no authorship, no per-block integrity, no native tables/images, and relies on a trusted gateway parser. Reusing it as *the* format would compromise renderer parity and tamper-evidence. It stays prior art and a v1.1 import path. |
| **Add `ResourceKind::Page`** | Edits PROTOCOL §9.1, changes the resource golden vectors and requires a firmware conformance change. The payload is opaque bytes with a MIME type either way; the kind adds no behaviour and creates permanent protocol surface. |
| **16-byte site-key fingerprint with the full key in the manifest** | Shorter address (32 vs 64 hex chars), but the address no longer authenticates anything until a manifest has been fetched; cached/offline pages cannot be checked against the address alone, a 128-bit fingerprint has a 2^64 birthday bound, and it needs another domain string. The address is not transmitted on air, so the size saving buys nothing. |
| **Uncompressed JSON as the only page format** | Larger airtime on every page and no canonical byte contract for fixtures; CBOR is already the protocol's plaintext convention. JSON is kept as the authoring/interchange form. |
| **Central page server / catalog service** | Contradicts local-first and adds a trust point and a takedown obligation; discovery is an optional v0.9 catalog/announce feature, not a dependency of v0.8. |
| **Automatic link-following / crawling / mirroring in v0.8** | Turns every reader into a fetcher and every bridge into a rehoster: unpredictable airtime, privacy leaks and copyright exposure. Explicit navigation now, opt-in mirroring with provenance labels in v0.9 under ADR-0019. |
| **Cache pages on every repeater immediately** | Flash wear and storage exhaustion on battery/solar boards, with no field data on write budgets; opt-in, quota-bounded repeater caching is v0.9. |

## 4. Consequences

**Positive**

* Mesh sites become readable with a bounded, predictable airtime cost: ≈ 9.8 s (computed) for a
  2 KiB page and 0 s for cached navigation at `MEDIUM_FAST`, instead of minutes for an HTML page.
* No firmware, relay, ARQ, pacing or vector change: the riskiest part of the protocol (the wire)
  is untouched, so the feature can ship as a v0.8 minor release
  ([ROADMAP §8](../ROADMAP.md#8-versioning-and-release-train)).
* Tamper-evidence is end-to-end and cheap: one Ed25519 signature per site version plus SHA-256 per
  block. A bridge, mirror or peer never has to be trusted for page content.
* One normative schema gives web, Android, TUI and the CLI a shared test surface (golden page
  fixtures) instead of four renderers drifting apart.
* Authors write plain structured text; presentation and accessibility improve with the app, not
  with every page.
* The same content-addressed block store enables the v0.9 deltas, catalog and mirroring work
  without a format rewrite.

**Negative / risks**

* **Per-block resource overhead.** A site sent as separate block resources pays a resource manifest
  and ACKs per block: an 8 KiB site as 5 page blocks is ≈ 40.3 s versus 30.6 s in one blob
  (computed, ≈ +30 %). Accepted in v0.8 for page-granular fetch and cached navigation; v0.9 deltas
  and version manifests reduce update cost, and block grouping can be revisited with data.
* **First paint exceeds the roadmap's literal "< 10 s" wording** (≈ 13–17 s computed at
  `MEDIUM_FAST`). Mitigation: state the index-document target separately, offer a root response
  that returns manifest + index in one transfer, and make the owner decide the wording
  (§9 item 1).
* **Signature and format surface are new.** A signing domain, a canonical encoding and a version
  scheme are permanent contracts. Mitigation: one ADR, one implementation in `openmesh-core`,
  fixtures that pin the bytes, and a governance rule (§2.10).
* **Long addresses.** 64 hex characters are unpleasant to type; the design relies on copy/paste,
  QR codes and links shared in messages. A shorter alphabet is an explicit owner decision before
  release (§9 item 5), and would be an address-format change.
* **No discovery.** An address is the only way to a site in v0.8; a manually typed address with no
  serving-node context may find no node. Mitigation: message-sender context and a node picker,
  with plain error copy; catalog/announce is v0.9.
* **Trust semantics can be misread.** "Verified" means "signed by this key", not "safe". Mitigation:
  explain it once in the UI and help corpus, show the short key, and never call content "trusted".
* **Privacy.** Fetching reveals the site key and page/block id to the serving node and to radio
  observers, and a bridge that decrypts private-channel pages can read them. Mitigation: explicit
  fetch only, no background traffic, private pages session-only by default, no page text in logs,
  and the same trust-boundary language as messages.
* **Quota defaults are guesses.** 64 MiB / 1 MiB / 1 024 sites are chosen, not measured; a wrong
  default is cheap to change but should not be presented as a benchmark (§9 item 3).
* **Hostile content.** Even declarative pages can be deceptive (bidi tricks, misleading labels,
  spoofed site names). Mitigation: bidi/control rejection, no markup, provenance labels, explicit
  link targets, no auto-follow.

## 5. Non-goals for v0.8

* Any remote code: JavaScript, CSS, HTML passthrough, SVG documents, iframes, forms, actions,
  WASM bundles. No executable content in a page, and no renderer that treats page text as markup.
* Loading `http(s)` resources from a page, or registering an `om:` OS protocol handler.
* Mirroring internet pages into OMPage, a catalog/announce service, block-level deltas, image
  tiers in bundles, Android renderer parity, and repeater/room-server page caches (all v0.9).
* A new `ResourceKind`, resource-manifest field, frame type, TTL/ARQ change or `PROTO_VERSION`
  bump; any change to `protocol/vectors/`.
* Multi-user site permissions, comments, likes, payments, or any server-side page state.
* Guarantees of freshness or availability: pages are cached data on a mesh, not a hosted service.

## 6. Compliance and documentation

* **No wire change.** OMP/1 frames, resource manifests/chunks/ARQ, AAD, dedup/TTL and
  `PROTO_VERSION` are unchanged; `protocol/vectors/` stays byte-identical, so no vector
  regeneration and no firmware conformance change. Firmware already decodes resource manifests
  generically (kind + MIME) and never interprets attachment payload bytes; the page MIME strings
  fit its existing 48-byte MIME buffer, so no firmware change is needed.
* **Crypto policy.** No new primitive and no new dependency: Ed25519 and SHA-256 are already used
  ([`crypto.rs`](../../crates/openmesh-core/src/crypto.rs)). The one new signing domain,
  `openmesh/v1/page-manifest`, is specified in this ADR and in
  [pages.md §5.3](../design/pages.md#53-signing-domain-and-payload); it is not reused for anything
  else and the payload is a 32-byte digest of the canonical manifest body.
* **API policy.** New REST routes must be added to `docs/api/openapi.json`
  (`scripts/check_openapi.py`); new WS events/commands follow the additive rule in
  [WEBSOCKET-API §7](../architecture/WEBSOCKET-API.md#7-versioning). Writes reuse the existing
  token, `confirm` and activity-log model ([ADR-0010](0010-ai-native-and-beginner-ux.md),
  [ADR-0012](0012-remote-mcp-and-gateways.md)); no second permission system.
* **UX/help policy.** The page UI follows
  [ux-help-system.md](../design/ux-help-system.md): plain language, trade-offs stated, airtime
  labels with units and comparisons, five radio link states, no dead ends. A help topic "Pages and
  sites" must land in `content/help/` + `index.json` in the same change.
* **Licensing.** Nothing from NomadNet/Reticulum is copied; the Micron model is cited as prior art
  and any importer (v1.1) must stay within the licence review described in
  [research §7.4](../research/nomadnet-bridge.md#74-licensing-obligations). OpenMesh remains
  AGPL-3.0-or-later ([ADR-0008](0008-agpl-3-0-licensing.md)).
* **Data protection.** Page text is user content: it must not appear in logs, activity entries or
  telemetry; only metadata (site key, version, bytes, block ids, outcomes) may be recorded.

## 7. Deferrals and owners

ADR-0018 is assigned to a concurrent hardware-status-indicators proposal; the next free numbers
are 0019 and 0020. Confirm the numbering at merge time.

| Deferred decision | Milestone | Owner record |
| --- | --- | --- |
| Backbone mirroring policy: what may be fetched/rehosted, URL→OMPage sanitisation, provenance labels, takedown path | v0.9 | **ADR-0019 (planned)**; see [ROADMAP §7 item 3](../ROADMAP.md#7-risks-and-open-decisions) |
| WASM app bundle sandbox: capabilities, signing, runtime limits, threat model | v1.1 | **ADR-0020 (planned)**; see [ROADMAP §7 item 5](../ROADMAP.md#7-risks-and-open-decisions) |
| Block-level deltas and version manifests | v0.9 | [ROADMAP v0.9](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks) |
| Site catalog / announce and discovery | v0.9 | [ROADMAP v0.9](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks) |
| Android Compose renderer parity against the same fixtures | v0.9 | [ROADMAP v0.9](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks) |
| Image tiers inside bundles and profile-aware "load images" | v0.9 | [ROADMAP v0.9](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks) |
| Repeater/room-server page cache with per-board quotas and wear data | v0.9 | [ROADMAP §7 item 2/4](../ROADMAP.md#7-risks-and-open-decisions) |
| Forms, declarative actions, feeds, interactive apps | v1.1 | [ROADMAP v1.1](../ROADMAP.md#v11--apps--interop-24-focused-weeks) |
| NomadNet/Micron importer | v1.1 | [ROADMAP v1.1](../ROADMAP.md#v11--apps--interop-24-focused-weeks) |

## 8. Validation plan

* **Core (`openmesh-core`, IO-free).** Schema round-trip JSON↔canonical CBOR; deterministic
  encoding bytes; block-id stability; manifest sign/verify including the exact domain string;
  rejection of tampered bodies, wrong site keys, block-hash mismatches, rollbacks, same-version
  equivocation and unknown format versions; path/address validation; every limit enforced.
* **Fixtures.** Golden page fixtures under `content/pages/` covering a 5-page text site, all block
  types, unknown blocks/keys, limits, and tamper/rollback cases, each with expected canonical bytes,
  hashes and a semantic render tree. Rust, web and (v0.9) Android replay the same fixtures.
* **Bridge.** Ingest of page-MIME resources; store dedup and atomicity; quota/LRU behaviour;
  private-cache default; no chat exposure of page blocks or `control` requests; REST contract and
  `scripts/check_openapi.py`; WS events.
* **Web.** Every fixture renders the expected semantic tree; address parsing/normalisation;
  provenance, cached/live/offline states; no external navigation, no HTML injection path; airtime
  labels and estimates; existing test suite green.
* **CLI.** `pages pack` byte-deterministic; `--profile` cap rejection (including the LONG_SLOW
  1 080 B effective cap); `pages validate`; publish round-trip against a demo bridge.
* **Protocol safety.** `cargo test --workspace --all-targets`; `git diff --exit-code --
  protocol/vectors` (must be a no-op); firmware host tests unchanged.
* **Docs/content.** `scripts/check_docs.py`, `scripts/check_help.py`; the help topic and operator
  notes land with the feature.
* **Not testable here.** No radios on the build host, so over-the-air first-load wall-clock numbers
  remain computed estimates until the v1.0 field gate; a two-bridge demo with `--sim` can verify
  flow, not radio timing.

## 9. Open questions for the human owner

1. **First-paint wording vs "< 10 s".** Accept "index ≤ 2 KiB, first paint ≤ 3.5 KiB, ≤ 15 s
   channel airtime at `MEDIUM_FAST`" (computed 13.4 s with a root response, 17 s with two pulls),
   or require a single root block containing manifest + index so the literal "< 10 s" holds.
2. **Ship flow C (pull) in v0.8?** The `control` request/response flow is specified but gated:
   including it makes first read work without a prior push; push-only is smaller and defers all
   pulls to v0.9 store-forward reads. Recommendation: include it, default-on for public sites,
   off for private ones, with the chosen rate limits.
3. **Quota defaults.** Confirm 64 MiB global / 1 MiB per site / LRU / 1 024 sites and
   `pages.cache_private=false`, or replace the numbers. Board-class defaults stay v0.9.
4. **Site key encoding.** Keep 64-hex (chosen, no new dependency, self-authenticating address) or
   adopt a shorter alphabet before release — addresses are shared out of band, so this is a
   one-way door for user-visible links.
5. **Authoring key source.** Site key = the node's Ed25519 identity key by default, or a dedicated
   `pages.key` encrypted at rest (site survives identity reset, one more secret to manage)?
6. **Request policy numbers.** Confirm/replace 1 request/s/sender, 60/min/sender, 20 s client
   timeout, serve-cached-only, no proxying.
7. **Deferral ADR numbers.** Confirm ADR-0019 = mirroring (v0.9), ADR-0020 = WASM sandbox (v1.1),
   or merge them into one OpenWeb-extensions ADR (ADR-0018 is taken).
8. **MCP scope.** Confirm read-only `pages_get`/`pages_cache` plus confirm-gated `pages_publish`
   in v0.8, and the help-topic title ("Pages and sites").
9. **Link activation.** Confirm explicit confirmation before opening an `om://` link and that an
   OS protocol handler is a v0.8 non-goal.

Sign-off on items 1–3 unblocks the core and bridge code; items 4–9 can be decided during
implementation but before the v0.8 release.
