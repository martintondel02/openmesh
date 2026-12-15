# OMPage site catalog and announce — v0.9 contract

**Status:** proposed for v0.9 · **Applies to:** `openmesh-core` (`pages_catalog` module, new),
`openmesh-bridge` (catalog ingest, hint store, REST/WS — a later slice), `openmesh-cli`
(`pages catalog …` — a later slice), `apps/web` (catalog list — a later slice), `apps/android`
(parity from v0.9), `content/pages/fixtures/catalog/` (golden fixture).
**Decision record:** [ADR-0013](../adr/0013-openweb-pages.md) (v0.8 pages decision; §7 deferred
the site catalog/announce to v0.9).
**Related:** [pages.md](pages.md) (v0.8 OMPage contract — unchanged), [pages-deltas.md](pages-deltas.md)
(v0.9 deltas — a sibling feature, not a dependency), [PROTOCOL.md §9](../architecture/PROTOCOL.md#9-resources-images-voice-notes-long-text)
(resources), [PROTOCOL Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes) (worked
sizes), [ROADMAP v0.9](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks),
[WEBSOCKET-API.md](../architecture/WEBSOCKET-API.md), [AI-NATIVE.md](../architecture/AI-NATIVE.md),
[ux-help-system.md](ux-help-system.md).

> Goal: give a user an entry point to public sites **other than typing an address**, without a
> central directory, a crawler or a new protocol object. A **catalog** is a small, unsigned,
> canonical-CBOR list of public site hints. It rides the **existing attachment resource path** on
> the **built-in Public Mesh channel**. Entries are hints only: the signed site manifest is still
> the sole provenance, and nothing in a catalog is displayed as verified content.

There is **no OMP/1 frame, header, `ResourceKind`, `ResourceManifest`, TTL, vector or firmware
change**. The catalog is an opaque attachment payload with
`application/openmesh-page-catalog+cbor` (38 bytes, below the firmware's 48-byte MIME buffer).
No new crypto primitive and no new signing domain are introduced: v0.9 catalogs are unsigned.

---

## 1. Problem: an address is the only entry point

v0.8 deliberately shipped **no discovery** ([ADR-0013 §7](../adr/0013-openweb-pages.md#7-deferrals-and-owners)):
a user can read a site only after receiving an `om://<site-key>/<page>` address from a message, a
QR code or another person. That is the right trust model — a full 32-byte key authenticates the
content immediately — but it is a poor **front door**:

* a new user sees an empty app with an address bar and no idea what exists on the mesh;
* a site owner has no low-cost way to say "my public site exists" to people who have not met them;
* a local community cannot publish a short list of its public sites (trail conditions, a room
  schedule, a harbour notice board) without sending five addresses by hand.

The v0.9 ROADMAP asks for "site catalog/announce; discovery (so an address is not the only entry
point)". This document defines the smallest mechanism that satisfies that sentence while keeping
the v0.8 trust and airtime properties.

### 1.1 Goals

1. **Address is no longer the only entry point.** A user can browse a small list of public site
   hints and open one with an explicit tap.
2. **Local-first and optional.** Any node may publish a catalog; any node may ignore catalogs
   entirely. There is no central service, no mandatory index and no crawl.
3. **No new wire objects.** The catalog is an attachment resource with a new MIME string. Relays,
   ARQ, pacing, TTL, store-and-forward and firmware treat it exactly like any other attachment.
4. **No second authority.** Catalog metadata is untrusted. Opening a site fetches its signed
   manifest; the signature and per-block hashes are the only provenance.
5. **Bounded.** A document is small, entry-limited, rate-limited and freshness-filtered, so a
   hostile or broken publisher cannot force large UI lists, large transfers or a large cache.

### 1.2 Non-goals

* A global directory, search engine, ranking service or internet-backed catalog.
* Automatic crawling, prefetching or background fetching of catalogued sites.
* Private-site discovery. A catalog is public by construction.
* Catalog signing, publisher reputation, moderation or takedown policy (see §10).
* A new `ResourceKind`, a new `AppMessage` kind, a new control request or a protocol-version bump.

---

## 2. Terms

| Term | Meaning |
| --- | --- |
| **Catalog document** | One canonical-CBOR `page-catalog` value (§4), carried as one attachment resource. |
| **Catalog entry** | One public site hint: site key, version, title, page count/bytes, update time, optional expiry, home-channel hint and short description. |
| **Hint** | Unauthenticated metadata that may be displayed, filtered, sorted and discarded. Never authority. |
| **Announce** | Publishing one catalog document as an attachment resource on the Public Mesh channel. |
| **Tracked entry** | The local catalog entry currently kept for a site key (bridge or client). |
| **Conflict** | An incoming entry with the same site key and the same version but different metadata. The tracked entry wins; only a strictly greater version may replace it. |
| **Stale** | An incoming entry whose `version` is lower than the tracked version (or lower than a verified manifest version). It is rejected. |
| **Expired** | An entry whose optional `expires_ms` is at or before the receiving clock. It is skipped for merge/display. |

---

## 3. Discovery model options and the chosen one

| Option | What it would cost | Why not chosen for v0.9 |
| --- | --- | --- |
| **Central catalog service** (HTTP or bridge-hosted directory) | A trust point, an operator with takedown/moderation duties, a privacy/logging surface, an availability dependency; ADR-0013 already rejected a central page server | Contradicts local-first; an internet service is not reachable from a mesh-only node; the owner explicitly deferred it |
| **Crawl / query peers for site lists** | A request protocol, rate/abuse policy, a new control payload or app-message schema, traffic-analysis exposure, unbounded load | Too large and too leaky for the first discovery step; it also blurs hint collection with site fetching |
| **DHT / distributed index** | A new routing and storage layer, Sybil/abuse and privacy problems; far beyond one v0.9 slice | Not justified by a small public mesh |
| **Public-mesh catalog documents (chosen)** | One MIME string, a tiny canonical schema, a rate limiter, a hint store and UI | Reuses the existing resource path and Public Mesh; no central authority; opt-in by listening; bounded by design |
| **Manual address book / file import** | Very small, but still requires the user to find the list | Useful as a complement (export/import is a deferred CLI follow-up, §10), not as the primary announce surface |

**Chosen model: public-mesh catalog documents.** A catalog is published as one ordinary
`ResourceKind::Attachment` resource to the built-in **Public Mesh** channel
([`public_channel.rs`](../../crates/openmesh-core/src/public_channel.rs), channel id
`a16d63142854cef4`). Clients and bridges that are listening collect the document, validate it,
merge its entries as **hints** into a local catalog, and let the user explicitly open a site. The
document is not a request and expects no response. No private channel is ever a catalog scope.

Why this shape fits the mesh:

* **Airtime is shared.** A catalog is a few frames on a channel people already carry; it does not
  open a new request/response exchange.
* **No new trust anchor.** Anyone can publish a catalog, including a malicious node. Because the
  entries are only hints, that grants the publisher no ability to forge a site: the site key and
  signed manifest still do all the authenticating.
* **No query metadata.** There is no "who has site X?" request in v0.9, so a catalog does not leak
  a user's interest in a specific site to the network.
* **Graceful absence.** A node that never enables catalogs behaves exactly as v0.8. A bridge that
  does not understand the MIME routes it like any unknown attachment or drops it; there is no
  protocol failure.

---

## 4. Catalog document format (canonical CBOR)

### 4.1 Carrier and MIME

| Property | Value |
| --- | --- |
| Resource `kind` | `ResourceKind::Attachment` (existing; no new kind) |
| MIME | `application/openmesh-page-catalog+cbor` (38 bytes, new constant `MIME_PAGE_CATALOG_CBOR`) |
| Channel scope | The built-in **Public Mesh** channel only; a catalog is never a direct resource and never a private-channel resource |
| Content address | `SHA-256(canonical catalog bytes)` (`CatalogDocument::id`), used for dedupe/diagnostics, **not** for trust |
| Chunking/ARQ | Existing 180-byte chunks, window, ACK and pacing; no change |
| Firmware | No change; the MIME fits the existing 48-byte buffer and the payload is opaque bytes |

The MIME starts with `application/openmesh-page`, so the bridge's existing page-MIME routing
already claims it. The bridge catalog slice MUST match this MIME **before** the page-block and
manifest branches: a catalog is neither a page document nor a signed manifest.

### 4.2 CDDL

```cddl
page-catalog = {
  v:           1,                       ; catalog format major version
  entries:     [* catalog-entry],       ; 1..8, unique by site, ascending site key
}

catalog-entry = {
  site:         bstr .size 32,          ; full Ed25519 site key
  version:      uint,                   ; latest known manifest version, 0 = unknown
  title:        tstr,                   ; 1..64 safe characters
  pages:        uint,                   ; 1..8
  bytes:        uint,                   ; 1..65536 page bytes
  updated_ms:   uint,                   ; author-asserted site update time
  expires_ms?:  uint,                   ; optional, MUST be > updated_ms
  channel?:     bstr .size 8,           ; optional public home-channel hint
  description?: tstr,                   ; optional 1..160 safe characters
}
```

Field order is normative for the encoder. Optional fields are **omitted** when absent, never
encoded as `null`. Unknown keys remain ignorable by older readers, as everywhere in OMPage v1
(pages.md §4.4); a decoder drops them on re-encoding.

| Field | Type | Rule |
| --- | --- | --- |
| `v` | uint | MUST be `1`. A reader refuses any other version instead of guessing. |
| `entries` | array | 1–8 entries; unique site keys; canonical order is ascending raw 32-byte site key. |
| `site` | 32-byte bstr | Full Ed25519 public key, the same identity as an `om://` address. No fingerprint form. |
| `version` | uint | Latest site-manifest version the publisher knows; `0` means unknown. A hint never downgrades a tracked or verified version (§6.3). |
| `title` | tstr | 1–64 Unicode scalar values, control/bidi-safe; display hint, not the signed index-page title. |
| `pages` | uint | 1–8, matching `pages.md` `MAX_PAGES_PER_SITE`. |
| `bytes` | uint | 1–65 536 page-document bytes; display/abuse bound, not a measurement. |
| `updated_ms` | uint | Author's clock in Unix milliseconds; display/sort only. |
| `expires_ms` | uint (optional) | MUST be greater than `updated_ms`. Expiry is a hint; it never invalidates a signed manifest. |
| `channel` | 8-byte bstr (optional) | Public home-channel hint copied from the manifest. Never a private channel id. |
| `description` | tstr (optional) | 1–160 Unicode scalar values, control/bidi-safe. Unauthenticated publisher text; renderers escape it. |

`pages` and `bytes` are deliberately redundant with the signed manifest: they let a client show a
size/airtime hint before fetching anything. Once the manifest is fetched, the verified manifest's
page count and sizes replace them in the UI.

### 4.3 Canonical and deterministic encoding

* Definite lengths only; no indefinite-length items, tags, floats, `null`, booleans or nested
  structures beyond the schema.
* Map keys are text strings in the field order above; duplicate keys are rejected.
* Entries are **sorted by ascending raw 32-byte site key** (not by hex text). The encoder sorts;
  the decoder normalizes an unsorted input into the same order. Duplicate site keys are rejected,
  never silently merged.
* Text is valid UTF-8 and passes the control/bidi safety rule of pages.md §4.3 (C0 except `\t`/`\n`,
  C1, DEL, ALM/LRM/RLM, the 202A–202E embeddings/overrides and the 2066–2069 isolates). Invalid
  UTF-8 rejects the document; a safety violation rejects the entry.
* The decoder rejects a document larger than 2 048 B before parsing and rejects trailing bytes
  after the CBOR value. Re-encoding a canonical input is byte-identical; re-encoding a tolerated
  non-canonical input produces the canonical form (unknown keys dropped, entries sorted).

The same logical catalog therefore always produces the same bytes and the same content id. The id
is useful for transport dedupe and diagnostics; it is **not** a signature.

---

## 5. Limits and computed size/airtime bounds

### 5.1 Hard schema bounds

| Bound | Value | Why |
| --- | --- | --- |
| `MAX_CATALOG_BYTES` | 2 048 B | Equal to the v1 manifest-envelope bound; about one manifest of airtime |
| `MAX_CATALOG_ENTRIES` | 8 | Equal to `MAX_PAGES_PER_SITE`; a hostile document cannot force a large list |
| `MAX_TITLE_CHARS` | 64 | Fits a list row on a phone without wrapping |
| `MAX_DESCRIPTION_CHARS` | 160 | One short paragraph; still optional |
| `MAX_ENTRY_PAGES` | 8 | Cannot claim more pages than a manifest may hold |
| `MAX_ENTRY_PAGE_BYTES` | 65 536 | Abuse/display bound, not a measurement; the real cap is the profile policy |
| `ANNOUNCE_INTERVAL_MS` | 300 000 (5 min) | Sustained per-site announce rate |
| `ANNOUNCE_BURST` | 2 | Allows one immediate correction |
| `MAX_TRACKED_ANNOUNCE_SITES` | 256 | Local memory/abuse bound for the limiter table |
| `DEFAULT_MAX_AGE_MS` | 7 days | Chosen default freshness window for display/filtering |

These are **chosen product/abuse defaults**, not measurements. A packer MUST still apply the
target profile's `util::max_attachment_bytes(profile, region)` cap (pages.md §6.2). On `LONG_SLOW`
that cap is 1 080 B (computed from `util.rs`), so a catalog must be trimmed rather than silently
truncated.

### 5.2 Computed frames and airtime

The numbers below are **computed estimates, not field measurements**. They use the repository's
conservative heuristic from [pages.md §6.4](pages.md#64-airtime-computed-estimates-and-the-honest-restatement):
`frames = ceil(bytes / 180) + 4` (one manifest, the chunks and four ACKs), each 240-byte frame at
611 ms on `MEDIUM_FAST` ([PROTOCOL Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes);
5 KiB = 34 frames). `LONG_SLOW` uses 13 509 ms/frame from the same appendix. Real transfers are
cheaper when ACKs are small and more expensive when retries or duty-cycle pacing intervene.

| Catalog | Bytes | Chunks | Frames (computed) | `MEDIUM_FAST` airtime (computed) | `LONG_SLOW` airtime (computed) |
| --- | --- | --- | --- | --- | --- |
| Checked-in fixture (3 entries) | 708 | 4 | 8 | 4 888 ms (≈ 4.9 s) | 108 072 ms (≈ 1 min 48 s) |
| Hard bound | 2 048 | 12 | 16 | 9 776 ms (≈ 9.8 s) | 216 144 ms (≈ 3 min 36 s) |

These are per catalog resource, before duty-cycle wall-clock stretching. On `EU868` (10 % duty,
[`util.rs`](../../crates/openmesh-core/src/util.rs)) the wall clock is at least ten times the
airtime, which is why an announce is occasional and rate-limited, and why a catalog is tiny
compared with a site bundle (8–16 KiB target, ROADMAP §4.3).

---

## 6. Announce semantics

### 6.1 What is sent, and where

* **Resource kind:** `ResourceKind::Attachment` — the existing kind. There is deliberately no
  `ResourceKind::Catalog`.
* **MIME:** `application/openmesh-page-catalog+cbor`. The payload is exactly the canonical catalog
  bytes from §4.
* **Scope:** the built-in **Public Mesh** channel only (channel id `a16d63142854cef4`, whose PSK is
  published by design). A catalog MUST NOT be sent as a direct resource and MUST NOT be sent to a
  private channel: the whole point is public discovery.
* **No control payload.** There is no new `AppMessage` kind, no `"OM/catalog/…"` request text and
  no response. An announce is one resource transfer; receivers may ignore it silently.
* **No acknowledgement.** A publisher learns nothing from publishing beyond what the resource
  transport already reports. A catalog is not proof that anyone received or accepted it.

Publishing is explicit: a user, or a bridge acting for its user with the existing token/confirm
rules, chooses to announce. There is no automatic announce timer in this contract. A client MUST
NOT announce a catalog merely because it opened the app.

### 6.2 Rate, burst and abuse caps

The core [`AnnounceLimiter`](../../crates/openmesh-core/src/pages_catalog.rs) is a pure,
time-injected token bucket keyed by site key:

* burst **2** announces; one token refilled per **5 minutes** per site;
* at most **8 entries** and **2 048 bytes** per document;
* at most **256** site keys tracked by one limiter, least-recently-seen evicted deterministically;
* a denied attempt consumes no token; a backwards clock mints no token.

This yields a sustained ceiling of one announce per site per 5 minutes, with an immediate second
attempt allowed for a correction. The limiter is a courtesy/abuse dampener, not an authorization:
anyone can claim a site key in a document, so a bridge MUST additionally apply a **per-source-node**
cap when the catalog surface lands (proposed defaults in §10: one catalog per 5 minutes and at most
12 per hour per source node). The two limits together protect the channel and the local hint store
without pretending to be a global reputation system.

### 6.3 Dedupe, replay and old-version rules

There is **no document sequence number**. A catalog is a hint snapshot, so downgrade protection is
per site and version:

1. **Document dedupe.** Compute the canonical content id. An identical document already processed
   is dropped without re-merging.
2. **Expired entries.** An entry whose `expires_ms` is at or before the receive time is skipped and
   counted as `expired`; an all-expired document is a no-op, not an error.
3. **Stale versions.** If the incoming `version` is lower than the tracked catalog entry's version,
   it is stale and rejected (counted). The tracked entry is never downgraded.
4. **Duplicate versions.** Same version and identical metadata is `unchanged`. Same version with
   **different** metadata is a conflict: the tracked entry wins and the incoming entry is counted
   as `conflicts`. Only a strictly greater version may replace the tracked metadata. This is the
   catalog analogue of the manifest equivocation rule, adapted to an unsigned hint: first-seen
   metadata is kept until the site (or a newer hint) supersedes it.
5. **Newer versions.** A strictly greater version replaces the tracked entry, subject to the size
   and entry caps. The new hint still says nothing about the site's real manifest version; opening
   the site verifies the manifest and the verified version then wins over the hint.
6. **Replayed documents.** Because an old document contains only stale, duplicate or conflicting
   entries, replaying it is a no-op (or changes only entries the receiver never tracked). It cannot
   roll a site back or rewrite metadata at an equal version.
7. **Verified manifest wins.** If a verified site manifest has version `V`, a catalog entry with
   `version < V` MUST NOT be shown as current. A catalog entry with `version > V` is a claim; it
   may be shown as "newer version announced" but the UI MUST NOT present the claimed pages or
   bytes as verified until a manifest with that version is fetched and verified.

### 6.4 No private sites

* A catalog entry MUST describe a **public** site. A private site (a site intended for direct
  messages or a private channel) MUST NOT appear in a catalog.
* `channel`, when present, MUST be a **public** home-channel hint, typically the Public Mesh
  channel. A private channel id MUST NOT be copied into a catalog: the catalog is broadcast on a
  public channel and the hint would leak membership.
* A bridge SHOULD refuse to announce entries for sites it only caches privately, and SHOULD let
  the user deselect private sites from an announce.
* These are contract/UX rules, not cryptographic enforcement. A receiver cannot tell a private
  site key from a public one until it fetches the manifest; it simply MUST NOT auto-open anything
  from a catalog.

---

## 7. Trust model

**A catalog entry is a hint, never authority.**

* The only provenance for site content is the v0.8 chain: the full 32-byte site key from the
  address, the Ed25519 signature over the exact manifest body, and `SHA-256` per block
  (pages.md §5). A catalog never weakens, replaces or bypasses that chain.
* `title`, `description`, `pages`, `bytes`, `updated_ms`, `expires_ms` and `channel` are
  **unauthenticated publisher text/numbers**. They may be wrong, stale, hostile or crafted to
  impersonate a familiar title. UI MUST label them as unverified hints and MUST NOT render a
  catalog title with a "verified" badge.
* Opening a catalog entry is the existing `om://` flow: fetch the manifest, verify the signature
  and site key, then render pages only after per-block hash verification. If the manifest is
  unavailable, show the ordinary no-answer state; a catalog listing is not evidence that a site is
  online.
* Catalog metadata is replaced by verified manifest metadata as soon as the manifest arrives
  (page count, sizes, version, home channel).
* **No catalog signature in v0.9.** The module exposes no signing or verification API. Signing a
  hint list would introduce a second trust anchor, a new `openmesh/v1/...` domain, a key lifecycle
  and a question ("who is allowed to sign a catalog?") that the hint model does not need. If a
  future version adds an optional signature, it MUST be a v2 catalog with an explicit `sig` field,
  a new domain string, an ADR amendment and a new fixture round; it MUST NOT reuse
  `openmesh/v1/page-manifest`, and an unsigned catalog MUST remain valid so v0.9 peers keep
  working.
* Catalog ordering, filtering and "freshness" are convenience, not trust. A malicious publisher
  can list any key; the defense is that the user still verifies the site, not that the catalog is
  trustworthy.

UI copy therefore says, in plain language: "From a Public Mesh catalog — not verified yet. Open
to check the site's signature." (See [ux-help-system.md](ux-help-system.md) for no-dead-end and
jargon rules.)

---

## 8. Privacy considerations

* **The Public Mesh is public.** Its PSK is published in
  [`public_channel.rs`](../../crates/openmesh-core/src/public_channel.rs). Anyone can read a
  catalog, including observers who are not participants in any community. Catalogs carry no
  confidentiality and MUST NOT contain private or personal data.
* **Publishing links the publisher to the listed sites.** The resource frames carry the source
  node id, and an announce is timed. A node that announces a community catalog reveals that it is
  interested in or associated with those public sites. This is inherent in a public announce;
  users must opt in and see what will be published.
* **No private sites, no private channel ids.** See §6.4. A private channel id in `channel` would
  leak membership to every listener.
* **No browsing history.** A catalog does not record who opened what. Bridges MUST store catalog
  hints as a clearable public list, not merge them into a user's browsing/activity history, and
  MUST NOT send analytics. The existing activity-log metadata rules apply.
* **No automatic fetch.** A catalog never triggers a fetch. Opening an entry is explicit, so the
  catalog itself does not leak a user's interest in one specific site to the mesh; the later
  explicit fetch follows the v0.8 flow-C metadata rules.
* **Description hygiene.** Titles and descriptions are public text. Publishers should not put
  names, locations, phone numbers or other personal data in them; receivers should render them as
  untrusted text with no link/HTML interpretation.
* **Timestamps are claims.** `updated_ms` and `expires_ms` come from the publisher's clock. They
  are used only for sorting and freshness display; they are not proof of recency and must not be
  used for access control or security decisions.
* **Local rate limits are not identity.** The per-site token bucket is a local dampener. It does
  not prevent a determined attacker from rotating site keys or source nodes; the bridge's
  per-source cap and the small document size bound the damage.

---

## 9. What this slice adds, and what does not change

### 9.1 Core module (this slice)

[`crates/openmesh-core/src/pages_catalog.rs`](../../crates/openmesh-core/src/pages_catalog.rs) is
IO-free and deterministic:

| API | Purpose |
| --- | --- |
| `CATALOG_FORMAT_VERSION` (1), `MIME_PAGE_CATALOG_CBOR`, `catalog_limits` | Format, MIME and hard bounds. |
| `CatalogEntry` | One site hint; `validate`, `is_expired`, `is_fresh`, `is_stale_against`. |
| `CatalogDocument` | `new`, `validate`, `canonical_bytes`, `decode`, `id`, `size`, `same_document` (document dedupe), `entry`, `is_fresh`, `fresh_entries`, `merge`. |
| `MergeReport` | Counts added/updated/unchanged/stale/conflicts/expired for one merge. |
| `AnnounceLimiter` | Pure, time-injected per-site token bucket; burst, refill, tracked-site cap. |

The module has no clock, no I/O, no randomness, no network and no crypto. It does not inspect a
frame, resource kind or resource manifest. It is usable by the bridge, CLI, FFI and simulator
without a radio.

### 9.2 Fixture and tests (this slice)

* [`content/pages/fixtures/catalog/`](../../content/pages/fixtures/catalog/README.md): three-entry
  TEST-ONLY catalog, canonical CBOR and generated `expected.json` (ids, hash, size, limits,
  computed bounds, merge cases). The primary entry is checked against the signed `text-site`
  manifest; the other two site keys are deterministic TEST-only derivations documented in the
  fixture README.
* [`crates/openmesh-core/tests/pages_catalog.rs`](../../crates/openmesh-core/tests/pages_catalog.rs):
  canonical round-trip, unknown-key tolerance, oversize/version/trailing/invalid-UTF-8 rejection,
  limit/safety/duplicate rejection, merge stale/duplicate/conflict/newer/overflow behaviour, rate
  limiter edges, freshness helpers, fixture replay and no-drift.
* Unit tests in the module cover the canonical order and the limiter core.

Regeneration is opt-in:

```text
OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core --test pages_catalog \
    regenerate_catalog_fixture -- --ignored
```

The normal test run never writes fixtures. Changing expected bytes is a schema change under this
document and needs a reviewed regeneration, like the page and delta fixtures.

### 9.3 What does not change

* **OMP/1 wire:** frame format, 240-byte MTU, headers, AEAD/AAD, dedup/TTL, announce layout,
  `PROTO_VERSION` — unchanged. No new vectors and no `gen_vectors` run.
* **`ResourceKind` / `ResourceManifest`:** no new kind and no new field. A catalog is
  `Attachment` + MIME.
* **Resources:** chunking (180 B), window, ACK, ARQ, pacing, retry budgets, `MAX_RESOURCE_BYTES`
  and `util::max_attachment_bytes` are reused unchanged.
* **Crypto:** no new primitive, domain, key or signature. Catalogs are unsigned.
* **Firmware:** no change; the MIME is 38 bytes (below the 48-byte buffer) and the payload is
  opaque.
* **v0.8 pages:** `pages.md`, the page/manifest MIME set, the page store, flow A/B/C and the REST
  surface are unchanged. Catalog is additive and optional.

---

## 10. Deferred follow-up slices (not implemented here)

The core slice ends at validated in-memory documents and merge helpers. The following surfaces
are deliberately left for later v0.9 slices; the shapes below are proposals, not implemented
contracts. Each requires its own tests and, for REST, `docs/api/openapi.json` plus
`scripts/check_openapi.py`.

### 10.1 Bridge: ingest, hint store, REST and WS

* Route `application/openmesh-page-catalog+cbor` **before** the page-block/manifest branch. Decode
  with the core limits; drop invalid/oversize documents; never ingest a catalog as a page block.
* Persist a clearable hint table keyed by site key and version, with first/last-seen times and a
  source tag. Apply the merge rules in §6.3; never overwrite a higher tracked version. Enforce a
  per-source-node cap (proposed chosen defaults: one catalog per 5 minutes, at most 12 per hour)
  and the existing token/confirm rules for publishing.
* Proposed REST (additive, token rules as for other pages writes):
  * `GET /api/pages/catalog?fresh=1&limit=50` →
    `200 { "updated_ms": …, "entries": [ { "site_key", "version", "title", "pages", "bytes",
    "updated_ms", "expires_ms"?, "channel"?, "description"?, "source": "announce"|"manual",
    "first_seen_ms", "last_seen_ms", "fresh": bool } ] }`.
  * `POST /api/pages/catalog/announce` body
    `{ "confirm": true, "catalog": "<base64 canonical catalog bytes>" }` →
    `202 { "id": "<sha256>", "entries": 3, "published": true }`; `400` malformed/limit, `401`
    unauthenticated, `409` conflict with a higher tracked version, `413` oversize. Publishing must
    be confirm-gated and must require the user to have selected public sites only.
  * `DELETE /api/pages/catalog` → `200 { "cleared": N }` (local hints only; never affects sites or
    cached pages).
* Proposed WS event `page_catalog`:
  `{ "type": "page_catalog", "id": "<sha256>", "received_ms": …, "entries": [ …same entry shape… ] }`.
  It reports a validated hint document; it never triggers a page fetch.
* The existing `GET /api/pages/sites` response should gain a `"source": "catalog"` marker for
  tracked-but-not-cached sites (or a parallel catalog list); the UI must still show them as
  unverified until the manifest is fetched.

> **Bridge implementation note (v0.9 slice, this tree).** The shapes above are implemented in
> `crates/openmesh-bridge/src/catalog.rs` (hint store), `runtime.rs` (Public Mesh resource ingest
> and the announce transfer) and `http/mod.rs` (REST). Storage is a **durable, clearable** redb
> table at `<data-dir>/pages/catalog.redb`, separate from the page store; a hint list can be
> re-announced, but persisting it keeps discovery stable across a restart and matches §8's
> "clearable public list". The merge applies the §6.3 rules per entry via the core
> `CatalogEntry`/`CatalogDocument` helpers, remembers canonical document ids for replay dedupe,
> and keeps 256 hints (32 per source origin, 512 remembered documents). Ingest is accepted only
> for resources whose channel is the built-in Public Mesh channel; direct and private-channel
> catalogs are dropped before decode. The bridge-side ingest limiter (one catalog per source per
> five minutes, twelve per hour) is separate from the core per-site `AnnounceLimiter`, which gates
> `POST /api/pages/catalog/announce` (burst 2, one per five minutes; `429` with
> `retry_after_ms`). Entries learned from the mesh carry `source:"announce"`; a local confirmed
> announce stores its own selection as `source:"manual"`. `DELETE /api/pages/catalog` clears
> hints only. No OMP/1 frame, `ResourceKind`, manifest field, vector or firmware change is
> involved; this note records the implementation, it does not change the contract.

### 10.2 CLI

Implemented in v0.9.0 (all explicit, no daemon auto-announce):

* `openmesh-cli pages catalog list [--fresh] [--json]` — read `GET /api/pages/catalog`, marked
  unverified; `--json` prints the endpoint body unchanged.
* `openmesh-cli pages catalog export --out <file>` — rebuilds one canonical catalog document from
  the fresh hints (refuses overwrite and more than eight entries) and writes pure canonical CBOR;
  a stdout header states that it is unsigned.
* `openmesh-cli pages catalog import <file> [--yes]` / `announce <file> [--yes]` — decode with the
  core limits, then `POST /api/pages/catalog/announce` with an explicit confirm.
* `openmesh-cli pages catalog clear [--yes]` — `DELETE /api/pages/catalog`; hints only.
* `openmesh-cli pages validate <bundle> --catalog <file>` — decode/report limits and compare a
  bundle against a hint as warnings only (hints are never authority).
* `pages browse --catalog` was not added; `pages browse` keeps the address flow and the web
  Discover tab owns the hint list UI.

### 10.3 Web catalog UI

* A "Discover" / "Sites" list backed by `GET /api/pages/catalog`: title, short site key, page
  count/bytes, age, a clear **"Unverified hint"** badge and the source ("Public Mesh catalog").
* Explicit actions only: **Open** (fetch + verify the manifest, then render), **Hide**, **Block**
  (locally by site key), **Clear catalog**. No automatic fetch, no prefetch, no remote search.
* Show the verified manifest's page count/version once fetched; if the hint and manifest disagree,
  the verified values win and the hint is visibly superseded.
* Empty state and offline state are no-dead-end states: "No public sites have been announced yet.
  You can still open an address." with the address bar and help topic linked.
* Live updates from the `page_catalog` WS event; the list is a hint cache, not a browsing history,
  and is cleared by `DELETE /api/pages/catalog`.
* Accessibility and plain-language rules follow [ux-help-system.md](ux-help-system.md); no new
  runtime dependency is required.

### 10.4 MCP and Android

* MCP: read-only `openmesh_pages_catalog` listing hints with `"verified": false`, plus the existing
  `pages_get` to open a site. No MCP announce tool in the first slice; if added later it is
  confirm-gated like `pages_publish`. Update AI-NATIVE.md §1.1 and
  [`docs/agents/mcp.md`](../agents/mcp.md) in the same change (contract parity).
* Android: Compose catalog list parity from v0.9, replaying the same fixture; no new FFI surface
  until the bridge REST shape is fixed.

### 10.5 Further deferrals

* Catalog signing, publisher identity/reputation and trust lists.
* Per-publisher reputation, moderation, takedown policy and cross-operator directories.
* Catalog search/ranking over remote data, catalog deltas and incremental sync.
* Address-book sync, QR-based catalog sharing, NomadNet/Micron import.
* Any private-site discovery (explicitly out of scope, likely never).

---

## 11. Testing and acceptance

For this core slice the acceptance gates are:

1. `cargo test -p openmesh-core` — the new integration tests plus the existing pages/delta suites.
2. `cargo clippy -p openmesh-core --all-targets -- -D warnings` and `cargo fmt --all -- --check`.
3. `python3 scripts/check_docs.py` — this document and the fixture README links resolve.
4. `cargo test -p openmesh-core --test pages_catalog` replays the checked-in fixture byte-for-byte
   and verifies the primary entry against the signed `text-site` manifest.
5. No `protocol/vectors/` change; no firmware change; no new golden-vector generation.

Not covered by this slice (and therefore not claimed): bridge ingest/persistence, REST/WS, CLI,
web/Android UI, MCP and any field/radio measurement. The airtime numbers in §5 are computed
estimates from the protocol's own frame model.

---

## 12. Quantitative claims and their sources

| Claim | Source |
| --- | --- |
| Frame payload 240 B, 22-byte header; resource chunks 180 B; 24-chunk window; ACK every 8 | [PROTOCOL §4, §9.2/§9.3](../architecture/PROTOCOL.md#92-chunks) |
| 240 B frame = 611 ms (`MEDIUM_FAST`), 13 509 ms (`LONG_SLOW`); 5 KiB image = 34 frames ≈ 17.8 s | [PROTOCOL §9.4](../architecture/PROTOCOL.md#94-size-policy), [Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes) |
| `frames = ceil(bytes / 180) + 4`; fixture 708 B = 4 chunks = 8 frames = 4 888 ms; bound 2 048 B = 12 chunks = 16 frames = 9 776 ms | Computed by `crates/openmesh-core/tests/pages_catalog.rs` from the pages.md §6.4 heuristic; `expected.json` records the numbers |
| `LONG_SLOW` catalog estimates 108 072 ms / 216 144 ms | Same frame counts at 13 509 ms/frame |
| Catalog MIME 38 bytes; firmware MIME buffer 48 bytes | Computed from the string; [`om_messages.h:186-188`](../../firmware/lib/openmesh/include/openmesh/om_messages.h) |
| Public Mesh channel id `a16d63142854cef4`; published PSK, no confidentiality | [`public_channel.rs`](../../crates/openmesh-core/src/public_channel.rs) |
| Site key is 32 raw bytes / 64 lowercase hex; manifest and block bounds | [pages.md §5](pages.md#5-site-key-manifest-and-signature), [`pages.rs`](../../crates/openmesh-core/src/pages.rs) |
| Catalog bounds 2 048 B / 8 entries / 64-char title / 160-char description / 64 KiB entry bytes | **Chosen product/abuse bounds in this contract**, not measurements |
| Announce 5-minute interval, burst 2, 256 tracked sites, 7-day default freshness | **Chosen defaults in this contract**, not measurements |
| Profile attachment caps and `LONG_SLOW` effective 1 080 B | [`util.rs`](../../crates/openmesh-core/src/util.rs) (computed from the function); pages.md §6.2 |
| Bridge proposed per-source caps (1 per 5 min, 12/hour) | **Chosen proposed defaults for a later slice**, not implemented here |

---

## 13. Open decisions for the owner

1. **Announce surface ownership.** Is public-mesh anonymous hint publishing acceptable as the only
   discovery mechanism for v0.9, with bridge/CLI/web announce explicitly opt-in? (This document's
   proposal.)
2. **Per-publisher cap on the bridge.** Confirm the proposed 1 per 5 minutes / 12 per hour per
   source node, or set stricter limits before the bridge slice starts.
3. **Default freshness window.** Seven days is chosen for hints; a shorter window reduces stale
   lists but hides quiet communities. The UI may expose a filter either way.
4. **Catalog signing.** This contract deliberately ships unsigned hints. If the owner wants
   publisher identity later, it needs a v2 schema and a new domain/ADR rather than an optional field
   bolted onto v1.
