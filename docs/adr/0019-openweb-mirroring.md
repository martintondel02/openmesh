# ADR 0019 — OpenWeb mirroring: opt-in URL → OMPage copies with signed provenance

* **Status:** **accepted** (2026-12-15). All eight open decisions in §9 and the design's §13 were
  confirmed with their recommended answers by the owner, who delegated the choice to the agent
  team with the instruction to pick what is best for users. Implementation proceeds behind the
  opt-in `enabled=false` default; activation still needs the external security review in §9 item 8.
  Normative details: [pages-mirroring.md](../design/pages-mirroring.md).
* **Date:** 2026-12-15
* **Decision record:** MADR-style; amends [ADR 0013](0013-openweb-pages.md) with one optional,
  additive manifest key (`mirror`) and a v0.9 bridge policy. It does **not** change OMP/1, the
  OMPage v1 block set, the signing domain, `protocol/vectors/` or the v0.8 page contract.
* **Related:** [ADR 0009](0009-backbone-mode.md) (always-on bridge/backbone), [ADR 0010](0010-ai-native-and-beginner-ux.md)
  (beginner UX, one help corpus, activity log), [ADR 0012](0012-remote-mcp-and-gateways.md)
  (remote operations and scopes), [ADR 0014](0014-identity-seed-encryption-at-rest.md) (key
  material at rest), [pages.md](../design/pages.md) (v0.8 page contract),
  [pages-deltas.md](../design/pages-deltas.md) (v0.9 deltas), [PROTOCOL.md](../architecture/PROTOCOL.md)
  (resources), [BACKBONE.md](../architecture/BACKBONE.md) (the always-on host that can fetch
  over HTTPS), [research/nomadnet-bridge.md](../research/nomadnet-bridge.md) §6–§7 (prior art:
  page proxy, sanitisation, hostile-content threat model).
* **Prior art:** the NomadNet page proxy design (fetch one path on explicit user action, size
  caps, timeouts, conservative parse, no execution, no automatic link-following) is the closest
  precedent. It is a model to relate to, not code to copy, and its licence boundary
  ([research §7.4](../research/nomadnet-bridge.md#74-licensing-obligations)) still applies.

## 1. Context

### 1.1 What v0.8 shipped, and what it leaves open

v0.8.0 ships signed OMPage v1 sites over the existing attachment-resource path, a bridge-only
durable page store (64 MiB global / 1 MiB per site / 1 024 sites, owner sign-off), explicit
flow-C pull, and the web/CLI reader. The v0.9 delta contract is landing separately. None of
that creates content: an `om://` address is the only entry point, and if nobody publishes or
serves a site, there is nothing to read.

The v0.9 roadmap line is:

> backbone site mirror (URL → sanitized OMPage, clearly labelled)

and the milestone exit criterion is "mirroring is opt-in and audited"
([ROADMAP §4.4](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks)). ADR-0013 deferred the
policy here, and pages.md §7/§10 point at this record.

### 1.2 Why mirror at all

Three product reasons, in order of importance:

1. **Discovery and bootstrapping.** A new mesh with no authors has no sites. An operator can
   make a small, curated set of public pages readable without asking every reader to find a
   publisher first. A mirror is not a search engine or a web proxy; it is a deliberate,
   named selection.
2. **Offline reach.** A backbone or always-on bridge can fetch over HTTPS when the radio
   cannot, then serve the sanitized copy over the existing page path. A reader later gets it
   from cache with zero airtime, exactly like an authored site.
3. **Operator-curated sites.** Communities can mirror a handful of public-interest pages
   (weather, trail status, a local notice board) under a known operator, with a visible label
   saying who copied what and when. That is a social trust decision, not a protocol one.

What mirroring is **not**: a general web proxy, a crawler, a search index, a feed reader, a
way to execute remote HTML/JS, or a claim that the mirror speaks for the source. Those are
different products with different threat models, and the roadmap explicitly refuses browsing
the regular web over LoRa or running arbitrary remote code by default
([ROADMAP §3](../ROADMAP.md#3-north-star-and-non-goals)).

### 1.3 Why this needs an ADR rather than a bridge option

Mirroring combines six risks that the v0.8 page design did not have to answer:

* **Copyright and terms.** The operator rehosts third-party content. The AGPL covers the
  bridge code, not the mirrored page. A mirror must be opt-in, attributable and removable.
* **Privacy.** Fetching reveals the bridge's IP address and the requested URL to the source.
  The source URL becomes public provenance. Credentials, cookies and query-string secrets
  must never be involved, and page text must never reach logs.
* **Staleness.** The source has no signed version. A mirror can be days old; the UI must say
  so, and the bridge must not silently pretend freshness.
* **Impersonation.** A source website has no OpenMesh site key. A mirror must never sign as
  the source, reuse source branding as if it were the author, or let a reader believe the
  source published the OMPage copy.
* **Sanitisation.** HTML is executable, hostile input. The sanitizer is a security boundary:
  no scripts, styles, forms, iframes, SVG, event handlers, external fetches or HTML
  passthrough; bounded parsing; deterministic output.
* **Takedown and resource abuse.** A mirror can be used as an SSRF probe, a rehosting service
  or a disk/CPU sink. It needs an allowlist, HTTPS-only fetch, size/time/redirect limits, a
  concurrency cap and an explicit removal path.

### 1.4 Threat model

| Threat | What can go wrong | Required answer |
| --- | --- | --- |
| Copyright / licence breach | Operator rehosts an article without permission; OpenMesh looks like a piracy service | Off by default; operator-curated allowlist; provenance; no crawl; documented takedown; no public mirror directory in v0.9 |
| Privacy leak to source | Fetch reveals bridge IP + URL; query strings carry tokens; logs retain content | HTTPS only; no credentials/cookies/userinfo/query; no page text in logs; metadata-only audit; explicit opt-in |
| Privacy leak to readers | A reader's interest is visible to its bridge and radio observers (as with any page fetch) | Same trust-boundary language as v0.8 pages; explicit fetch; no background reader traffic; mirror label says who chose the content |
| Stale content | Source changed or disappeared; mirror shown as current | ETag/Last-Modified checks; signed `updated_ms` is a claim; UI shows "Checked copy · may be out of date"; no auto-delete; operator refresh |
| Impersonation | Mirror looks like the source's official site | Separate mirror key; signed provenance; mandatory "Mirrored copy" callout; no source logo/favicon; never "authored by <source>" |
| Sanitisation bypass | HTML/CSS/JS/forms/SVG/data URLs escape into the renderer | Text-only profile; allowlist of elements; drop active content and unknown attributes; no HTML string ever reaches the renderer; fuzz/negative fixtures |
| Takedown failure | A removed page stays cached and served | Remove/disable the mirror entry (not just the cache); staged takedown version; `purge` path; factory reset clears the page store |
| SSRF / network abuse | Mirror is pointed at localhost, RFC1918, metadata services, or open redirects | Allowlist; resolve and reject non-global addresses; revalidate every redirect; connect only to checked addresses; ignore proxy env vars |
| Resource abuse (disk/CPU) | 100 MiB page, 100 000-node DOM, decompression bomb | `max_source_bytes`; decoded cap; node/depth caps; 20 s deadline; 4 KiB output default; profile cap; quotas |
| Resource abuse (airtime) | A mirrored site is huge and expensive to serve | Same OMPage limits and profile caps; UI airtime estimate; no auto-fetch; cache-first |
| Mirror key compromise | Attacker signs arbitrary mirror versions | Dedicated key at rest (ADR-0014); rotation creates a new site address; old copies remain but are clearly old; no source key involved |
| Supply-chain / parser bug | New HTML parser dependency is vulnerable or licence-incompatible | Licence review + NOTICE; bounded tokenizer; fuzz corpus; no script execution; parser is never exposed to a browser context |

## 2. Decision

1. **Mirroring is opt-in, off by default, and operator-curated.** No fetch happens on upgrade,
   on startup with default config, or because a page contains a link. An operator enables a
   mirror and lists the exact source URLs. The allowlist is required and has no wildcard or
   default entry.
2. **One mirror site per bridge, at most four mirrored pages in v0.9.** A mirror site is one
   OMPage site (one site key) whose pages are sanitized copies of configured HTTPS URLs. The
   OMPage schema allows up to eight pages; four is a v0.9 product cap to leave room for signed
   provenance inside the 2 KiB manifest hard cap. More pages or a second mirror site require
   another bridge/key and are out of scope.
3. **Fetching uses HTTPS only, with a strict SSRF/credential policy.** Scheme `https`, port
   443, no userinfo, query or fragment, host on the allowlist, global-unicast address only,
   revalidated after each redirect, no cookies/auth/client certificates/proxy env, fixed
   request headers, 256 KiB source cap (encoded and decoded), 20 s deadline, at most three
   redirects, at most two concurrent fetches. No crawling and no link following.
4. **The sanitizer is text-only and deterministic.** Profile `omp-mirror-html/1` maps a
   conservative HTML subset to OMPage blocks; scripts, styles, forms, iframes, SVG, canvas,
   media, event handlers, `data:`/`blob:`/`javascript:` URLs and images are dropped. The same
   source bytes and profile produce the same canonical OMPage bytes and block id. A mirrored
   page that is shortened says so in a signed callout; truncation is never silent.
5. **The mirror signs its own copy; it never signs as the source.** Each bridge has a
   dedicated mirror Ed25519 key, stored encrypted at rest (ADR-0014), never the node identity
   key used for authored sites and never a source key. The manifest is a normal OMPage v1
   manifest signed with the **existing** domain `openmesh/v1/page-manifest`; no new domain is
   introduced. The manifest body gains one optional `mirror` provenance map (source URL per
   page, operator label, sanitizer profile), covered by the existing body-hash signature. This
   is an additive successor amendment to ADR-0013: the key is optional, a manifest without it is
   byte-identical to v0.8, and the signature domain/verification algorithm do not change.
6. **Provenance is signed and also visible without v0.9 code.** Every mirrored page begins
   with a `callout` block saying it is a mirrored copy and naming the source host. v0.8
   readers that ignore the new `mirror` key still render that callout, so they do not present
   the page as authored content. v0.9 clients additionally show the signed provenance.
7. **Refresh is conditional, paced and version-safe.** The bridge uses ETag/Last-Modified
   conditional GET, never refreshes faster than 15 minutes, defaults to once per 24 hours,
   and bumps the mirror's OMPage version only when the signed page set changes. The version
   counter is persisted independently of the page cache: clearing the cache must not reset a
   mirror to version 1. At most two manifest records are retained; stale blocks follow the
   normal content-addressed GC/grace rules.
8. **Mirrored sites live in the existing page store and obey the existing quotas.** They are
   pinned by default (operator content, LRU-exempt up to 25 % of the global quota), share the
   content-addressed block store with authored/cached sites, and count as one of the 1 024
   sites. A mirror refresh that would exceed the per-site 1 MiB or global 64 MiB quota fails
   closed and keeps the previous version.
9. **Audit records metadata only.** Mirror enable/disable/add/remove, refresh outcomes,
   versions, byte counts, durations and errors go to the existing 256-entry activity log.
   Never page text, fetched HTML, ETags, cookies, credentials or response headers.
10. **UI labels are mandatory and distinguish authored, mirrored and example content.**
    "Mirrored copy" always names the source host and the mirror operator and says it may be
    out of date. The source is shown as text/copyable address, not as a clickable external
    link or source branding. "Checked" still means "signed by the mirror key", not "the
    source is correct" and not "safe".
11. **Takedown is a local operator action, not a remote protocol.** Disabling or removing a
    mirror entry is distinct from clearing the cache. A staged takedown version can tell
    peers the mirror is gone; immediate purge skips the courtesy version. There is no remote
    deletion request, no automatic removal on a source 404, and no promise that a copy
    already cached by another node disappears.
12. **No wire, API or renderer change is required by this ADR.** OMP/1 frames, resources,
    ARQ, pacing, `ResourceKind`, `ResourceManifest`, `PROTO_VERSION` and
    `protocol/vectors/` are untouched. The mirror is an application-level producer of
    ordinary page MIME blocks. Any new REST/WS/CLI/MCP surface is a separate implementation
    slice that must add OpenAPI coverage and follow the additive WS rule.

## 3. Alternatives considered

| Option | Why not |
| --- | --- |
| **Full web proxy, headless browser or "reader mode" service** | A 100 KiB HTML page is ≈ 5 min 50 s of airtime and ≈ 58 min wall clock at `EU868`'s 10 % duty cap (computed, [pages.md §6.4](../design/pages.md#64-airtime-computed-estimates-and-the-honest-restatement)), and a headless browser executes remote code — the two things the roadmap refuses. |
| **Rehost raw HTML as an attachment and render it in a WebView** | Reintroduces XSS, remote CSS/fonts, script execution and renderer drift; bypasses the OMPage block model and its limits. The v0.8 contract deliberately has no HTML passthrough. |
| **Sign the mirror with the source's key or preserve a source signature** | A normal website has no OpenMesh key; copying a key would be impersonation. Even for an OMPage source, re-signing is impossible without the source seed, and re-serving the original signed site is caching (v0.8), not mirroring. |
| **No provenance in the manifest; label only in bridge metadata** | A v0.8 or third-party client would show a mirror as an authored site. Provenance that is not covered by the signature can be altered by a rehost. The callout plus signed `mirror` map keeps attribution with the copy. |
| **Automatic crawling / following links / mirroring entire domains** | Turns the bridge into a crawler: unbounded airtime, copyright exposure, load on sources, SSRF surface, and no clear takedown unit. One configured URL per page is auditable and removable. |
| **Images in v0.9 mirroring** | Image tiers in bundles are a separate v0.9 deliverable, and image fetch UX/size policy is not settled for mirrors. Text-only first; an image profile needs its own decision. |
| **A central mirror catalogue or public mirror directory** | Adds a trust point, a discovery/abuse policy and a takedown obligation that the local-first design does not need. Operator-curated local mirrors first; catalogue is a separate v0.9 feature. |
| **Use the node identity key for the mirror site** | The same key cannot hold two conflicting manifests; a bridge that authors pages under its node key and mirrors under the same key would create rollback/equivocation against itself. A dedicated mirror key keeps the two sites separate. |
| **Allow query strings in source URLs** | Query strings often carry tokens, tracking ids or signed parameters. The source URL is published in signed provenance and in caches; rejecting query strings avoids publishing a secret. Operators can use a canonical path. |
| **Mirror on every repeater** | Repeaters have no HTTPS uplink and flash-wear constraints; repeater caching is a separate v0.9 deliverable, not a mirroring feature. |

## 4. Consequences

**Positive**

* A new mesh can offer a small, readable, labelled set of public pages without an author,
  and readers can keep them offline at zero airtime after the first fetch.
* No OMP/1 change, no vector regeneration, no firmware change: the mirror produces ordinary
  page blocks on the existing resource path.
* Provenance is end-to-end: the mirror key signs the copy, the `mirror` map is covered by the
  existing manifest signature, and a v0.8 reader still sees a "Mirrored copy" callout.
* The sanitizer is a small, testable, deterministic boundary instead of a browser engine.
* Quotas, LRU, private-cache and clear semantics reuse the v0.8 page store rather than adding
  a second storage system.

**Negative / risks**

* **Copyright and terms remain the operator's responsibility.** Opt-in, attribution,
  takedown and no-crawl reduce the exposure; they do not make rehosting lawful in every
  jurisdiction. Operators must have the right to mirror the source.
* **Staleness is inherent.** There is no source-signed freshness. ETag/Last-Modified and the
  "may be out of date" label are the honest answer; a source that changes without validators
  can be missed until the next refresh.
* **JavaScript-heavy sites are not mirrorable.** Text-only sanitization cannot run a client
  app. That is deliberate; a future JS-capable mirror would need a much larger threat model.
* **The mirror key is another key to manage.** Losing it means a new site address and a
  re-mirror; compromising it lets an attacker sign mirror versions. It is stored encrypted at
  rest and rotated by creating a new mirror site, not by silently reusing an old address.
* **Signed provenance adds manifest bytes.** The 2 KiB hard cap is binding, which is why v0.9
  caps a mirror at four pages and 256-byte source URLs. The packer must fail closed rather
  than drop provenance.
* **v0.8 clients cannot read the `mirror` map.** The mandatory callout is the fallback; those
  clients show a mirrored copy but not the source URL or operator label.
* **No promise of deletion.** Removing the local entry does not reach copies already cached
  by peers. The ADR says so instead of pretending a remote takedown exists.

## 5. Non-goals

* A general web proxy, browser, crawler, search engine, feed reader, sitemap ingest or
  automatic link following.
* JavaScript, CSS, HTML passthrough, SVG documents, iframes, forms, actions, WASM or any
  executable content in a mirrored page.
* Mirroring images, audio, video or binary downloads in v0.9.
* Signing a copy with the source's identity, copying source logos/branding as if official, or
  claiming the source authored the OMPage representation.
* Mirroring private/intranet URLs, URLs with credentials/query strings, non-HTTPS URLs, or
  content the operator has no right to rehost.
* A public mirror directory, a remote takedown API, a guarantee of freshness, or a guarantee
  that peers delete a cached copy.
* Any change to OMP/1, `ResourceKind`, `ResourceManifest`, `PROTO_VERSION`,
  `protocol/vectors/`, firmware, or the OMPage v1 block set/limits/signing domain.
* Any REST/WS/CLI/MCP implementation in this change. Those are separate slices with their own
  OpenAPI/WS/docs updates.

## 6. Compliance and documentation

* **Protocol.** No wire change. Mirrored pages are `ResourceKind::Attachment` blocks with the
  existing page MIMEs; chunking, ARQ, pacing, `MAX_RESOURCE_BYTES` and the profile caps apply
  unchanged ([PROTOCOL §9](../architecture/PROTOCOL.md#9-resources-images-voice-notes-long-text),
  [pages.md §6](../design/pages.md#6-transport-mapping-no-wire-change)).
* **Crypto.** No new primitive and no new signing domain. The mirror key is a normal Ed25519
  key; the signature is `Ed25519(mirror_sk, "openmesh/v1/page-manifest" ||
  SHA-256(body_bytes))`, exactly as in [pages.md §5.3](../design/pages.md#53-signing-domain-and-payload).
  The optional `mirror` map is covered by the body hash and therefore by the signature. Key
  material at rest follows [ADR 0014](0014-identity-seed-encryption-at-rest.md).
* **API policy.** This ADR does not add routes. The implementation slice must add token-
  authenticated, confirm-gated mirror routes to `docs/api/openapi.json` and
  `scripts/check_openapi.py`; WS changes must be additive fields/events under
  [WEBSOCKET-API §7](../architecture/WEBSOCKET-API.md#7-versioning). No second permission
  system: mirror writes use the existing token, `confirm` and activity-log model
  ([ADR 0010](0010-ai-native-and-beginner-ux.md), [ADR 0012](0012-remote-mcp-and-gateways.md)).
* **UX/help policy.** The mirror UI follows [ux-help-system.md](../design/ux-help-system.md):
  plain language, trade-offs stated, airtime labels with units and comparisons, five radio
  link states, no dead ends. A help-topic update and operator guide section are part of the
  implementation slice, not this design-only change.
* **Licensing.** OpenMesh remains AGPL-3.0-or-later ([ADR 0008](0008-agpl-3-0-licensing.md)).
  Mirrored content keeps its own licence/terms; the operator is responsible for the right to
  rehost it. No NomadNet/Reticulum code is copied; the research note's licence boundary
  applies. Any new HTML parser dependency must be compatible and recorded in `NOTICE`.
* **Data protection.** Page text and fetched HTML never appear in logs, activity entries or
  telemetry. Only metadata (source host/path, version, bytes, duration, outcome, error code)
  may be recorded. Source URLs are public provenance; query strings and credentials are
  rejected so that provenance cannot leak a secret.

## 7. Deferrals and owners

| Deferred decision | Milestone | Owner record |
| --- | --- | --- |
| Mirroring policy and threat model (this ADR) | v0.9 | This record; contract [pages-mirroring.md](../design/pages-mirroring.md) |
| Implementation: fetch client, sanitizer, mirror key, publish/refresh, API/CLI/MCP, UI | v0.9 | Bridge/backbone owner; slices in [pages-mirroring.md §11](../design/pages-mirroring.md#11-implementation-slices-for-the-bridgebackbone-owner) |
| Image mirroring / image tiers in mirrored pages | after v0.9 image-tier work | New decision; not part of this ADR |
| JavaScript-rendered pages / headless browser | not planned | Would need a sandbox and a much larger threat model (cf. ADR-0020) |
| Public mirror directory / cross-operator catalogue | separate v0.9+ feature | Discovery/abuse policy; not required for local mirrors |
| Remote takedown protocol | not planned | Local operator action only; no remote deletion |
| Multi-mirror-site hosting on one bridge | not planned for v0.9 | One mirror site per bridge; use another bridge/key |
| OBB/2 TLS for backbone-to-backbone mirror traffic | v1.0 | [ADR 0016](0016-obb-2-trust-model.md); mirror fetch is ordinary HTTPS today |

## 8. Validation plan

* **Sanitizer.** Fixture corpus of allowed, dropped, malformed, oversized and hostile HTML:
  scripts, event handlers, `javascript:`/`data:` links, forms, iframes, SVG, CSS `url()`,
  hidden nodes, bidi/control characters, nested lists/tables, over-limit documents. Assert
  deterministic OMPage bytes, block ids, truncation callouts and that no HTML/JS string
  reaches a renderer.
* **Fetch client.** Hermetic local HTTPS test server (self-signed test cert; no public
  network in CI): status/redirect/timeout/size/content-type/charset cases; SSRF address
  rejection; DNS/redirect revalidation; no credential/cookie/proxy headers; conditional GET
  304. No live internet test in the default suite.
* **Signing/provenance.** Manifest body with and without `mirror`; verify with the existing
  domain; tamper the `mirror` map and confirm signature failure; confirm v0.8-style readers
  ignore the key but still verify pages; assert the mandatory callout is present.
* **Versioning.** First publish v1; 304 no bump; dropped-content-only change no bump; page
  change bump; cache clear does not reset the counter; rollback/equivocation still rejected;
  quota failure keeps the previous version.
* **Quotas/cache.** Mirrored site pinned; dedup with an authored block; per-site/global quota
  enforcement; clear vs takedown vs factory reset; GC grace.
* **Audit.** Activity entries contain metadata only; no page text/fetched HTML/ETag/cookies
  in entries or errors.
* **Docs/API.** `python3 scripts/check_docs.py`, `scripts/check_help.py`,
  `scripts/check_openapi.py` once routes land. `git diff --exit-code -- protocol/vectors`
  must be a no-op; firmware host tests unchanged.
* **Not testable here.** No real source websites and no radios on the build host; mirror
  fetch tests use a local HTTPS server, and airtime numbers remain computed estimates until
  the v1.0 field gate.

## 9. Owner decisions (confirmed 2026-12-15)

The owner confirmed **every recommended answer below** on 2026-12-15 (decision delegated to the
agent team, "take whatever will be best for users"). Implementation follows these unless a
security review requires a change.

1. **Optional `mirror` manifest key.** Approve the additive v1 body key (recommended) or keep
   provenance out of the signed manifest and rely on the mandatory callout + bridge metadata.
2. **Mirror defaults.** 4 pages per mirror site, 4 KiB output per page, 24 h refresh, 15 min
   floor, 256 KiB source cap, 20 s timeout, 3 redirects (recommended); adjust if the owner
   prefers a smaller or larger first version.
3. **Dedicated mirror key.** Require a separate encrypted key (recommended) versus reusing an
   authoring key. The node identity key must not be used for both authored and mirrored sites
   because one key cannot hold two manifests.
4. **Pinning.** Pin mirrored sites by default (recommended) or let LRU evict them.
5. **Source URL strictness.** Reject query strings and fragments (recommended) or allow them
   with a warning that provenance becomes public.
6. **Takedown courtesy.** Publish a final takedown version and keep it 30 days (recommended)
   before purge, or purge immediately only.
7. **Surface.** Which of REST (`/api/pages/mirror*`), CLI (`pages mirror …`) and MCP
   (`pages_mirror`) ship in the first slice; every route needs OpenAPI coverage.
8. **Review gate.** Whether the sanitizer/fetch client needs an external security review
   before the default flips from `enabled=false` (the v0.9 default stays off regardless).
   **Confirmed:** external review is required before the default flips; the feature ships
   opt-in/off, and the review packet is prepared in
   [docs/operations/security-review-packet.md](../operations/security-review-packet.md) and the
   field plan in [docs/operations/field-qa.md](../operations/field-qa.md).
