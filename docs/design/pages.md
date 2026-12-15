# OpenWeb pages (OMPage v1) — v0.8 contract

**Status:** proposed for v0.8 · **Applies to:** `openmesh-core` (new `pages` module),
`openmesh-bridge` (page store + REST/WS), `openmesh-cli` (`pages` commands), `apps/web`
(renderer + address bar), `apps/android` (parity from v0.9), `content/pages/` (golden fixtures),
`content/help/` (help topic "Pages and sites"), `docs/api/openapi.json`.
**Decision record:** [ADR-0013](../adr/0013-openweb-pages.md) (proposed).
**Related:** [PROTOCOL.md](../architecture/PROTOCOL.md) §9 (resources), §16 (extension rules),
[media tiers](media-tiers.md) (airtime labels and size policy precedent),
[UX & help system](ux-help-system.md) (beginner copy and no-dead-end rules),
[NomadNet bridge research](../research/nomadnet-bridge.md) §6 (Micron page model, prior art),
[ROADMAP §4](../ROADMAP.md#4-next-openweb-clients-and-apps-v08--v13).

> Goal: make **mesh-native sites** readable on a 240-byte, duty-cycled channel without shipping
> a browser. A site is a signed, content-addressed set of small declarative page documents
> (**OMPage**); the client renders them with its own design system. Presentation ships with the
> app; only data crosses the air. The transport is the **existing resource path** — no frame,
> manifest, `ResourceKind` or vector change.

This document is the implementation contract. It is a *proposal* until the owner signs off the
items in §11; the ADR records the decision, this document records the details.

---

## 1. Problem and context

### 1.1 Why not HTML/JS

A Web page is a bundle of HTML, CSS, JS, fonts and images; a small modern page is 100 KiB+
before any content. The OMP/1 frame payload is **240 bytes** ([PROTOCOL §4](../architecture/PROTOCOL.md#4-frame-format));
resources chunk a blob into 180-byte pieces with ARQ ([PROTOCOL §9.2/§9.3](../architecture/PROTOCOL.md#92-chunks)).
At `MEDIUM_FAST` a full 240-byte frame is **611 ms** of channel time ([PROTOCOL §9.4](../architecture/PROTOCOL.md#94-size-policy)),
so a 100 KiB page is:

* **≈ 5 min 50 s of channel airtime** (573 frames × 611 ms, computed with the CLI calculator
  heuristic in §6.4), and
* **≈ 58 min of wall clock** under the `EU868` region's 10 % duty cap
  ([`util.rs:146-153`](../../crates/openmesh-core/src/util.rs)).

That is not a page load, it is an outage for everyone else on the channel. Streamed HTML also
executes remote code, which the project explicitly refuses by default
([ROADMAP §3](../ROADMAP.md#3-north-star-and-non-goals)).

### 1.2 What ships instead

1. **Presentation is client code.** The renderer (React on web, Compose on Android, text in the
   TUI; SwiftUI on iOS is planned for v1.2) owns layout, typography, colours and accessibility.
   Pages carry structure and text only.
2. **Pages are tiny declarative documents.** OMPage v1 is a flat list of blocks (heading,
   paragraph, list, quote, code, table, image reference, link, divider, callout) with hard size
   limits (§4).
3. **Sites are signed and content-addressed.** A site is an Ed25519 public key plus a set of
   SHA-256-addressed blocks; a signed manifest binds page paths to block hashes and versions
   (§5). Any client or bridge can cache, mirror and re-serve bytes without being trusted: the
   signature and hashes do the authenticating.
4. **Transport is the existing resource path.** Every page document and asset is an ordinary
   attachment resource (`ResourceKind::Attachment` + a page MIME), so firmware, relays, ARQ,
   pacing and store-and-forward are untouched (§6).
5. **Addressing is in-app.** `om://<site-key>/<page>` is a mesh address, not a browser URL; the
   client resolves it against its bridge's page cache and renders it locally (§7).

### 1.3 Prior art: NomadNet/Micron

The closest existing design is NomadNet's Micron markup, already studied for the planned
Reticulum bridge ([research §6.2](../research/nomadnet-bridge.md#62-structured-page-model)). The
gateway parses a conservative Micron subset into a JSON block model (`heading`, `text` with
spans, `link`, `bullets`, `rule`, `literal`) and must not abort on unknown constructs.

OMPage keeps the *shape* of that model — a flat block list, unknown constructs rendered as
placeholders rather than errors — but changes the properties that matter for an untrusted mesh:

| Property | Micron / NomadNet | OMPage v1 |
| --- | --- | --- |
| Encoding | line markup for 40/80-column terminals | JSON for authoring, canonical CBOR on the wire |
| Authorship | none on the page itself; node-identity trust | Ed25519 site key, signed manifest |
| Integrity | transport link only | SHA-256 per block + signed manifest |
| Presentation | terminal styling, colour codes | client design system, no styling in content |
| Discovery | link-following between nodes | explicit `om://` address; no auto-crawl |
| Rich blocks | some (tables, forms, images) | tables and image references in v1; forms later |

The Micron parser is prior art for the *model*, not code to copy; v1.3 plans a NomadNet importer
that maps Micron into OMPage ([ROADMAP v1.3](../ROADMAP.md#v13--apps--interop)).

---

## 2. Words used in this document

| Term | Meaning |
| --- | --- |
| **OMPage** | One page document: format version + flat block list (§4). |
| **Site key** | The site's Ed25519 public key, 32 bytes, carried in the address (§5.1). |
| **Block** | A byte string addressed by `SHA-256(block bytes)` (32 bytes, lowercase hex). Page documents and assets are blocks. |
| **Page manifest** | Signed document listing the site key, monotonic version, page paths → block hashes and asset blocks (§5.2). |
| **Site bundle** | A site's manifest + signature + all referenced blocks as one distributable unit. On disk it is a `.ompb` container; on the wire the blocks travel individually as attachment resources. |
| **Home channel** | Optional channel hint in the manifest: the channel a public site is published to. |
| **Page request** | A `control` app message asking a node for the manifest or one block (§6.3). App-level only; no new frame type. |

---

## 3. Site model at a glance

```
site key (Ed25519 pub, 32 B)
   │
   ├── manifest (signed)            block id = SHA-256(envelope bytes)
   │     v, site, version, updated_ms, index, channel?, pages[], assets[]
   │        pages[i] = { path, title, block: SHA-256(page bytes), size }
   │        assets[j] = { block, mime, size }        (image assets; empty in v0.8)
   │
   ├── page "index"   → block (CBOR OMPage document)
   ├── page "about"   → block
   └── page "…"       → block
```

* A **site key** may be the node's Ed25519 signing key or a dedicated authoring key (§5.1). It
  is *not* the 8-byte node id: a site can outlive the node that published it.
* Every block is fetched, hashed, and only then parsed. Unreferenced blocks received from a peer
  are ignored and dropped.
* Cached reads need no airtime; a first read needs the manifest plus the requested page (§6.4).

---

## 4. OMPage v1 document

### 4.1 Envelope

A page document is one flat block list plus a format version. There is no nesting, no template
language, no stylesheet, no script.

JSON (authoring/interchange form; canonical example under `content/pages/fixtures/`):

```json
{
  "v": 1,
  "blocks": [
    {"type": "heading", "level": 1, "text": "Trail notes"},
    {"type": "paragraph", "text": "Water is available at the hut until 20:00."},
    {"type": "list", "variant": "bullet", "items": ["hut", "spring", "ridge"]},
    {"type": "link", "text": "About this site", "to": "about"},
    {"type": "divider"}
  ]
}
```

Field names are the CBOR map keys. `v` is the **format major version**; a renderer MUST reject a
document whose `v` it does not implement (it renders an "update the app" state, not a partial
page) and MUST tolerate unknown *keys* inside a known version
([PROTOCOL §16](../architecture/PROTOCOL.md#16-versioning-and-extension-rules)).

### 4.2 Block types and limits

All text is UTF-8. Limits are normative (chosen here; they are not measurements). They exist so a
malicious page cannot exhaust memory or force a huge render.

| `type` | Fields | Limits (v1) |
| --- | --- | --- |
| `heading` | `level` 1–4, `text` | text ≤ 120 characters |
| `paragraph` | `text` | text ≤ 1 000 characters |
| `list` | `variant`: `bullet` \| `number`; `items[]` | ≤ 20 items, each ≤ 200 characters |
| `quote` | `text`, optional `attribution` | text ≤ 1 000; attribution ≤ 80 |
| `code` | `text`, optional `lang` | text ≤ 2 000; `lang` ≤ 16 characters; rendered as plain monospace text, never executed or syntax-injected |
| `table` | `columns[]`, `rows[][]` | 2–4 columns, 1–16 rows, cells ≤ 120 characters |
| `image` | `block` (SHA-256 hex), `alt`, optional `caption` | `alt` ≤ 160 characters; the block must be listed in the manifest `assets` with a supported image MIME (`image/png`, `image/jpeg`, `image/webp` or `image/avif`) and a declared size within the target profile cap. **v0.9 packers accept this block**; a v0.8 manifest still has an empty asset list and verifies unchanged. The renderer loads nothing until the user taps "load image" (§4.6) |
| `link` | `text`, `to` | `text` ≤ 80; `to` is a same-site path or an `om://` address (§4.6) |
| `divider` | — | — |
| `callout` | `variant`: `info` \| `tip` \| `warning`; optional `title`; `text` | title ≤ 80, text ≤ 500 |

Document limits:

| Limit | Value |
| --- | --- |
| Blocks per page | ≤ 64 |
| Page document size | target ≤ 2 KiB ([ROADMAP §4.3](../ROADMAP.md#43-targets-measured-not-promised)); hard limit is the target profile's `util::max_attachment_bytes` (§6.2) |
| Pages per site | ≤ 8 (v1; ROADMAP targets 3–5 page sites) |
| Assets per site | ≤ 16 image assets; each declared `size` ≤ min(target-profile cap, 24 KiB) and the total declared asset bytes ≤ 16 × 24 KiB. 24 KiB is the largest effective `max_attachment_bytes` in §6.2 (`SHORT_TURBO`/`SHORT_FAST`); `pages pack --profile` enforces the publisher's actual cap |
| Manifest envelope | target ≤ 1 KiB, hard ≤ 2 KiB |

### 4.3 Text rules

* Valid UTF-8, NFC recommended (not required; clients MUST render decomposed sequences correctly).
* No C0 controls except `\n` and `\t`; no C1 controls; no `U+0000`.
* Bidi control characters (`U+202A`–`U+202E`, `U+2066`–`U+2069`) and zero-width direction marks are
  rejected: they enable visual spoofing of labels and addresses.
* Text is rendered as text by the native view layer. A renderer MUST NOT pass page text to
  `innerHTML`, `dangerouslySetInnerHTML`, `v-html`, `WebView.loadData`, or any equivalent:
  the whole point of a declarative format is that page content is never markup.
* No automatic link detection inside paragraphs: `https://…` in a paragraph is plain text. Links
  exist only as `link` blocks with validated targets (§4.6).

### 4.4 JSON and canonical CBOR

The wire form is canonical CBOR ([`ciborium`](https://docs.rs/ciborium), definite lengths, no
floats, integers only, no tags, no indefinite-length items), matching the protocol's plaintext
convention ([PROTOCOL §5.3](../architecture/PROTOCOL.md#53-plaintext-payloads)) and the
`cbor_bytes`/`cbor_from_bytes` helpers in [`services.rs:649-659`](../../crates/openmesh-core/src/services.rs).

Mapping rules:

| JSON | CBOR |
| --- | --- |
| object with string keys | map with text keys, fields in schema order |
| `"v": 1` | unsigned int |
| text | UTF-8 text string |
| SHA-256 hex string | byte string (32); hex is the JSON-only rendering |
| `null`/absent optional key | key omitted (never a CBOR `null`) |

* Content addressing is over the **exact transported bytes**: the same page encoded as JSON and as
  CBOR has two different block ids. A bundle MUST use one encoding per block and record it in the
  block's MIME (`application/openmesh-page+cbor` or `application/openmesh-page+json`).
* `pages pack` emits CBOR by default; JSON is accepted for authoring and for human review. The
  manifest's page entry names the block hash, so the reader never has to guess.
* Unknown keys inside a known format version MUST be ignored by readers (same rule as CBOR
  payloads generally, [PROTOCOL §16](../architecture/PROTOCOL.md#16-versioning-and-extension-rules));
  they are covered by the block hash, so they cannot be injected in transit.

### 4.5 Unknown blocks and forward compatibility

A renderer MUST NOT fail a page because of a block type it does not know:

1. Skip the block and render an inline placeholder ("This page uses a block this app does not
   support" + "Update OpenMesh" action), or omit it in the TUI.
2. Count skipped blocks and surface the count in the page's diagnostics (advanced mode only).
3. Never interpret an unknown block's fields.

This mirrors the Micron rule ("unknown constructs MUST NOT abort the page") and PROTOCOL's
unknown-key tolerance. A *format* version bump (`v: 2`) is different: it may change semantics of
known blocks, so a v1 renderer refuses it instead of guessing.

### 4.6 Links, images and prohibited content

Allowed `link.to` targets in v1:

* a page path in the same site (`"about"`, `"notes/2026"`, §7.1 path grammar);
* an `om://<site-key>/<page>` address of another OMPage site (still rendered in-app).

Explicitly **not allowed** in v1, enforced by the packer *and* the renderer:

* remote JavaScript, CSS, fonts, or any `<script>`/`<style>`/HTML passthrough;
* iframes, objects, embeds, SVG documents (SVG can script; the bridge already refuses inline SVG,
  [`attachments.rs:60-79`](../../crates/openmesh-bridge/src/attachments.rs));
* `data:` URLs, `blob:` URLs, `javascript:` URLs, or any URL scheme other than `om:`;
* automatic loading of anything: a link is opened only on an explicit user action; images (v0.9)
  are fetched only after an explicit "load image (≈N s radio time)" action, through the bridge's
  per-block route (`GET /api/pages/sites/:key/block/:id`, §6.3), never from a URL in the page;
* forms, buttons, actions or any server-side state (v1.3 at the earliest, with its own ADR);
* WASM or any executable bundle (v1.3 at the earliest, future ADR-0020 planned, see §9 and [ADR-0013](../adr/0013-openweb-pages.md#7-deferrals-and-owners)).

A `link` whose `to` is an `http(s)://` URL is a pack error. If a hostile/broken site transmits one
anyway, the renderer shows the text with a "blocked external link" note and does not navigate.

---

## 5. Site key, manifest and signature

### 5.1 Site key format: full 32-byte Ed25519 public key

The canonical site key is the **full 32-byte Ed25519 public key**, written as 64 lowercase hex
characters. This is a deliberate choice over a shortened fingerprint:

| Option | Address length | What the address authenticates | Cost |
| --- | --- | --- | --- |
| **Full Ed25519 key (chosen)** | 64 hex chars (computed from 32 bytes) | Content is verified against the address immediately, including from cache and offline; no extra round trip or metadata needed | Longer address; QR/copy-paste recommended |
| 16-byte domain-separated fingerprint `SHA-256("openmesh/v1/page-site" ‖ pub)[0..16]`, full key in manifest | 32 hex chars | Only after fetching the manifest and checking the fingerprint; rollback/replay protection depends on that fetch | Shorter string, new domain and an extra trust step; a 128-bit fingerprint has a 2^64 birthday bound, so two keys could share one address and the address alone no longer proves which key signed a cached page |

The address is **not on-air data** (it is typed or pasted in the app), so a shorter encoding saves
no airtime. Authenticating a cached or offline page from the address alone is the property that
matters: a page cached yesterday must still verify today with no network. The shorter address
would buy ~32 characters and cost a new domain plus a weaker anchor. If a compact link format is
ever needed for the v0.9 catalog, it must be a separate decision (fingerprint + full key in the
manifest) and needs an ADR amendment.

* The site key MUST be the Ed25519 key that signs the manifest. It MAY be the node's signing key
  ([`crypto.rs:75-82`](../../crates/openmesh-core/src/crypto.rs)) or a dedicated authoring key
  stored like the identity seed (encrypted at rest, [ADR-0014](../adr/0014-identity-seed-encryption-at-rest.md)).
* The UI shows the full key in a "site info" sheet and a **short form** (first 8 hex characters +
  `…`, e.g. `3f9a2c10…`) for layout. The short form is display-only: an address input MUST contain
  the full 64 hex characters.
* Hex normalization: input is lowercased and whitespace-trimmed; 64 hex characters are required;
  any other length, `0x` prefix, base64 or checksummed format is rejected with a plain message.

### 5.2 Manifest

The manifest is transported as a page-manifest MIME block. Its envelope is canonical CBOR:

```cddl
page-manifest-envelope = {
  body: bstr .cbor page-manifest-body,   ; exact bytes, hashed and verified
  sig:  bstr .size 64,                   ; Ed25519 over the domain + SHA-256(body)
}

page-manifest-body = {
  v:          1,                          ; manifest format version
  site:       bstr .size 32,              ; Ed25519 public key
  version:    uint,                       ; monotonic per site key
  updated_ms: uint,                       ; author's clock, display only
  index:      tstr,                       ; root page path, e.g. "index"
  channel?:   bstr .size 8,               ; home channel hint (optional)
  pages:      [* page-entry],             ; ≤ 8 in v1
  assets:     [* asset-entry],            ; ≤ 16 image assets in v1; empty in v0.8
}

page-entry  = { path: tstr, title: tstr, block: bstr .size 32, size: uint }
asset-entry = { block: bstr .size 32, mime: tstr, size: uint }
```

* `block` is `SHA-256(page document bytes)`; `size` is the byte length. Both let a client show an
  airtime estimate *before* transferring the page.
* Duplicated `path` values, a missing `index` page or a duplicated asset block make the manifest
  invalid. Every page/asset `block` must be referenced at least once; one block MAY be referenced
  by several paths (identical bytes are stored once).
* An `assets` entry is an image asset: its `mime` MUST be one of the four image types above, its
  `size` MUST be non-zero and within the limits in §4.2, and an `image` block may reference only
  an entry with an image MIME. v0.8 manifests carry `assets: []` and need no migration; verifiers
  keep accepting them.
* ADR-0019 adds **one optional, additive key** for URL-mirrored sites, `mirror`, encoded after
  `assets`: signed provenance naming the mirror operator, sanitizer profile and per-page source
  URL, covered by the existing signature. It is absent for authored/v0.8 manifests, which stay
  byte-identical; the v1 contract above is otherwise unchanged. Contract:
  [pages-mirroring.md §5](pages-mirroring.md#5-signing-manifest-provenance-and-no-impersonation).
* The manifest envelope is the block that carries the site's version; its own transport id is
  `SHA-256(envelope bytes)`, but clients address it by site key ("root request", §6.3).

### 5.3 Signing domain and payload

New domain (this ADR is the required spec + decision):

```
signature = Ed25519(site_sk,
              "openmesh/v1/page-manifest" || SHA-256(body_bytes))          // 25 + 32 = 57 bytes
```

* The payload is a **digest of the exact body bytes**, not a re-encoded struct. Verification needs
  no canonical-CBOR implementation and no ambiguity about unknown keys: a verifier hashes the
  received body and checks the signature. This follows the repository's hash-then-sign pattern
  and the existing domain-separation style in
  [`services.rs:624-647`](../../crates/openmesh-core/src/services.rs).
* `body` MUST be canonical CBOR (definite lengths, schema field order, no floats/tags). This is a
  packer obligation checked by golden fixtures; verifiers do not re-encode (a future manifest
  version may add keys and still verify).
* The signature covers the site key, version, index path, page paths/titles/hashes/sizes and the
  asset list. A block cannot be substituted, a page cannot be moved, and a version cannot be
  downgraded without breaking the signature.

### 5.4 Tamper, version and downgrade rules

| Condition | Required behaviour |
| --- | --- |
| `envelope.body` hash + signature invalid | Reject the manifest. Do not cache it. Do not render its pages. Show "This site's content failed its signature check." |
| `body.site` ≠ address site key | Reject (address/content mismatch). |
| `v` ≠ 1 | Refuse with "This site needs a newer version of OpenMesh"; do not guess. |
| Block bytes hash ≠ manifest `block` | Reject that block, mark the page unavailable, keep the rest of the site. Surface in diagnostics. |
| Manifest `version` < cached version | Reject as a rollback; show "The copy you have is newer than what this node is offering." Offer the cached copy. |
| Manifest `version` = cached version but `SHA-256(body)` differs | Treat as **equivocation**: do not overwrite the cache; warn "This site published two different versions with the same number." |
| Manifest `version` > cached version | Verify, replace atomically, keep old blocks until no page references them, then garbage-collect. |
| Cache empty (first contact) | Trust-on-first-use: accept the highest version you can verify; record it. A first-contact replay of an old signed manifest is indistinguishable from the real site — this is a mesh, not a timestamped ledger. Display `updated_ms` as the author's claim, labelled as such. |
| Signature valid but content unwanted | "Verified" means *signed by this key*, not *trustworthy* or *safe*. The UI says exactly that; verification of a key is a human act (compare short keys). |

Freshness has no protocol-level clock: `updated_ms` is author-asserted metadata for display and
sorting. Pages do not expire; a stale page is shown with its cached time and version.

---

## 6. Transport mapping (no wire change)

### 6.1 Carrier: existing resources, with page MIMEs

Pages ride on the resource path introduced in v0.1: a sealed blob, a `ResourceManifest` with
`kind`, `mime`, `total_len`, `chunk_count`, `sha256`, sealed chunks and selective-repeat ARQ
([PROTOCOL §9](../architecture/PROTOCOL.md#9-resources-images-voice-notes-long-text)). The
plaintext of an `attachment` resource is the raw payload bytes
([PROTOCOL §9.1](../architecture/PROTOCOL.md#91-manifest)); for pages that payload is the block.

| Media type | Carries | Note |
| --- | --- | --- |
| `application/openmesh-page-manifest+cbor` | manifest envelope (§5.2) | root request response |
| `application/openmesh-page+cbor` | page document, canonical CBOR | default bundle encoding |
| `application/openmesh-page+json` | page document, JSON | authoring/interchange; a bundle MAY use it |
| `application/openmesh-page-bundle+cbor` | `.ompb` authoring container | **not** a wire object in v0.8; local pack/export only |

* The resource `kind` is **`ResourceKind::Attachment`** ([`services.rs:478-487`](../../crates/openmesh-core/src/services.rs)).
  There is deliberately **no `ResourceKind::Page`**: adding one would edit PROTOCOL §9.1, change
  the resource golden vectors and force a firmware conformance change for zero airtime or safety
  benefit. The MIME string distinguishes the payload; it is opaque to the protocol.
* The page MIMEs pass the bridge's MIME validator unchanged: its token set includes `+` and the
  structured-suffix form ([`attachments.rs:81-103`](../../crates/openmesh-bridge/src/attachments.rs)).
  `safe_inline_mime` returns false for them, so the bridge never serves a page block as inline
  active content from the bridge origin ([`attachments.rs:60-79`](../../crates/openmesh-bridge/src/attachments.rs)).
* Bridge behaviour on receipt: a resource whose manifest MIME starts with `application/openmesh-page`
  MUST be routed to the page store (or the page request flow), **not** exposed as a chat attachment
  bubble/download. This is an additive client behaviour; the wire is unchanged.
* Firmware compatibility: the longest page MIME is
  `application/openmesh-page-manifest+cbor` (39 bytes), below the 48-byte `mime` buffer in the
  firmware's resource-manifest decoder ([`om_messages.h:186-188`](../../firmware/lib/openmesh/include/openmesh/om_messages.h)),
  so it sees the whole string; it does not interpret it. No firmware change is needed.
* Existing ARQ, pacing, retry budgets and `MAX_RESOURCE_BYTES = 256 KiB`
  ([`engine.rs:139-141`](../../crates/openmesh-core/src/engine.rs)) apply unchanged. The 256 KiB
  figure is a receiver memory guard, not a product target: page blocks are bounded by the
  profile policy cap in §6.2.

### 6.2 Block sizing against the profile caps

`util::max_attachment_bytes(profile, region)` takes the smaller of the PROTOCOL §9.4 default cap
and a 90 s airtime budget, then clamps to one hour of airtime in duty-cycle regions
([`util.rs:262-286`](../../crates/openmesh-core/src/util.rs)). Effective values (computed from
that function; `EU868` has a 10 % duty cap, [`util.rs:146-153`](../../crates/openmesh-core/src/util.rs)):

| Profile | 240 B frame ([PROTOCOL §9.4](../architecture/PROTOCOL.md#94-size-policy)) | PROTOCOL default cap | Effective `max_attachment_bytes` |
| --- | --- | --- | --- |
| `SHORT_TURBO` / `SHORT_FAST` | 97 ms / 194 ms | 24 KiB | 24 KiB |
| `MEDIUM_FAST` | 611 ms | 12 KiB | 12 KiB |
| `LONG_FAST` | 2 034 ms | 6 KiB | 6 KiB |
| `LONG_SLOW` | 13 509 ms | 1 536 B | **1 080 B** (90 s budget clamps the default) |

Rules:

* Every block MUST be ≤ the effective cap of the **target profile** declared by the publisher;
  `pages pack --profile` enforces it for page documents and image assets alike. The publisher
  records nothing about the profile in the signature (a site can be re-packed for another profile),
  but SHOULD state it in the `.ompb` metadata and the site's publish record.
* Image assets use the same cap and the same resource transport as any other block. `pages pack`
  resolves each `site.json` asset file, verifies its declared SHA-256, adds the exact bytes to the
  bundle blocks map, and fails on a bad MIME, hash, size or profile cap instead of truncating.
* On `LONG_SLOW` the 2 KiB index target is unreachable: the index MUST be ≤ 1 080 B, which means
  text-only sites and shorter pages. Clients say so plainly ("this link is too small for a
  long-slow radio; ask the site owner for a text-only page").
* A site is normally published for the mesh's single radio profile; every node in a group must
  use the same profile ([glossary](../glossary.md)).
* A page that does not fit is a **pack error**, never a silent truncation. The packer prints the
  cap for the requested profile and suggests trimming or using a faster profile.

### 6.3 Distribution and fetch flows

Three flows, all over existing primitives:

**A. Authoring / local serve (v0.8 primary).**
`pages pack` produces a `.ompb`; `pages publish` uploads it to a bridge (REST, §10); the bridge
verifies the manifest, stores every block, and serves pages to its own clients with zero airtime.
This is what makes cached navigation instant.

**Authoring key and signing flow (implementation detail under ADR-0013).** The node identity's
Ed25519 key is the default site key (ADR-0013 §9 item 6). Keeping the seed out of the CLI, the
bridge exposes two token-authenticated routes: `GET /api/pages/authoring-key` returns only the
public site key (`{"site_key":"<64 hex>","algorithm":"ed25519"}`), and `POST /api/pages/sign`
accepts `{"confirm":true,"manifest_body":"<base64 canonical ManifestBody>"}`, checks that the
body's `site` equals the bridge identity's public key, enforces the §5.2 manifest limits, and
returns the detached Ed25519 signature plus the canonical `ManifestEnvelope` (`400`
malformed/unsupported, `401` unauthenticated, `409` site mismatch, `413` oversize). Signing is
deterministic, so the same body always yields the same signature. `pages pack` uses these routes
through its existing `--api`/`--token` client when `site.json` has no TEST-ONLY `test_key`; the
seed is never read or sent. The checked-in TEST-ONLY fixture key remains the deterministic offline
path for tests. If no bridge is reachable, `pages pack` fails with an actionable message instead
of inventing an offline key format.

**B. Publish to a remote bridge (v0.8).**
The author's bridge sends the manifest and each referenced block as ordinary **attachment
resources** to the serving bridge's node id, exactly like media today
([WEBSOCKET-API §6](../architecture/WEBSOCKET-API.md#6-attachments)). The receiving bridge
verifies each block against the manifest and ingests it into its page store. Cost is the usual
resource cost with per-block overhead (§6.4); the receiving side needs no new frame type and no
firmware change.

**C. Pull from a peer over the mesh (v0.8, explicit only).**
When a client opens an `om://` address that neither it nor its bridge has cached, it may ask a
**known node** for the site. The node comes from context — the sender of the message that carried
the link, or a node the user picks (the site key is self-authenticating, so a wrong pick is only a
denial, never a forgery). The request is an ordinary direct `AppMessage` with
`kind = control` ([`services.rs:402-415`](../../crates/openmesh-core/src/services.rs)); the
`control` kind already exists in OMP/1 app messages and is not a wire change.

```
request (direct message, text body):
  "OM/page/1 root <64-hex site key>"        → respond with the manifest block
  "OM/page/1 block <64-hex block id>"       → respond with one page/asset block
```

* Requests are ≤ 80 characters, so they fit in a single `Data` frame (163 bytes of plaintext in a
  short direct message, [Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes)).
* The response is a normal direct attachment resource with the page MIME. It is matched to the
  outstanding request by block id and verified before storage.
* Server rules: answer only blocks it actually has and is configured to serve (default: sites it
  published or explicitly cached); never proxy or crawl for a third party; at most one request
  per second per sender and ≤ 60 requests/min per sender (chosen defaults); silence on a cache
  miss. The client times out after 20 s, shows "no answer — the site may still be available on
  another node", and offers a node picker (a no-dead-end state, [UX §1.5](ux-help-system.md)).
* Client rules: at most one outstanding request per site; no background fetching; every request
  leaves metadata (sender + block id, never page text) in the message log and is shown in advanced
  diagnostics, not as a chat bubble.
* Compatibility: this is app-level. Relays and firmware forward frames as before. A bridge that
  does not understand the request ignores it (unknown `control` text). v0.8 bridges hide `control`
  messages from the chat stream so users never see protocol text.
* Owner decision (§11 item 2): whether v0.8 ships flow C at all, or is push-only until the v0.9
  store-forward read work. The address/verification design is identical either way.

**No auto-crawl.** A link block never triggers a fetch; opening a page is an explicit tap/Enter on
a validated target. This follows the research note's "never follow links automatically"
([§6.1](../research/nomadnet-bridge.md#61-fetch-flow)).

**D. Image-block read from the bridge (v0.9).**
`GET /api/pages/sites/:key/block/:id` returns the exact bytes of one manifest-referenced block
(image asset or page document) with its signed MIME. The route is token-authenticated, accepts only
a 64-hex block id (never a URL or path), re-hashes the cached bytes before serving, and applies the
same public/session-private visibility as the page route. `404` means unknown site, unreferenced
block or block not cached; `400` means a malformed id. The web/Android renderer calls it only after
the explicit "load image (≈N s radio time)" action and keeps the display guard (size/hash) on the
client; the bridge remains the verifier. Text pages need no block read at all.


### 6.4 Airtime: computed estimates and the honest restatement

All numbers below are **computed estimates**, produced with the repository's own calculator
(`openmesh-cli airtime`, which uses `util::lora_airtime_ms` and the conservative heuristic
`frames = ceil(bytes/180) + 4` — one manifest plus ~3 ACKs, each counted at the full 611 ms frame,
[`main.rs:507-570`](../../crates/openmesh-cli/src/main.rs)). Real transfers are slightly cheaper
because ACK frames are small (≈ 120 B, ≈ 335 ms, [Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes)),
and slightly more expensive when retries happen. Treat them as upper bounds, not promises.

Computed with `--profile MEDIUM_FAST --region EU868` (10 % duty cap):

| Payload | Frames | Channel airtime | Wall clock at 10 % duty |
| --- | --- | --- | --- |
| 512 B | 7 | 4.3 s | ≈ 43 s |
| 1 KiB (a small manifest) | 10 | 6.1 s | ≈ 1 min 01 s |
| 2 KiB (the index target) | 16 | 9.8 s | ≈ 1 min 37 s |
| 2.5 KiB | 19 | 11.6 s | ≈ 1 min 56 s |
| 3 KiB | 22 | 13.4 s | ≈ 2 min 14 s |
| 8 KiB | 50 | 30.6 s | ≈ 5 min 05 s |
| 16 KiB | 96 | 58.7 s | ≈ 9 min 46 s |
| 800 B (a delta) | 9 | 5.5 s | ≈ 55 s |

Anchors from the protocol itself: a 5 KiB image is ≈ 17.8 s and 34 frames at `MEDIUM_FAST`
([Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes)), a 240-byte frame is 611 ms,
and an 8 s Opus voice note is ≈ 23 s ([PROTOCOL §9.4](../architecture/PROTOCOL.md#94-size-policy)).
`SHORT_FAST` is 194 ms per frame, so the same 2 KiB page is 3.1 s (computed, matches
[ROADMAP §4.3](../ROADMAP.md#43-targets-measured-not-promised) "≈ 3 s at `SHORT_FAST`").

**Why the "8–16 KiB bundle in < 10 s" framing must be restated.** `ROADMAP §4.3` lists two
targets that are easy to conflate: *first page ≤ 2 KiB, first load < 10 s* and *small site bundle
≤ 8–16 KiB, fetched once and cached*. The computed numbers say:

* the **2 KiB index document alone** is ≈ 9.8 s of channel airtime at `MEDIUM_FAST` (≈ 8.9 s if the 3 ACK frames
  are counted at their 335 ms size instead of 611 ms — computed) — inside the 10 s target;
* a **first paint** is not one document: it needs the signed manifest, then the index page, plus
  two tiny requests when pulling from a peer. Budget: manifest ≤ 1 KiB (6.1 s) + index ≤ 2 KiB
  (9.8 s) + two 519 ms request frames (≈ 1.0 s) ⇒ **≈ 17 s** of channel airtime (≈ 2 min 50 s wall
  clock at `EU868` 10 %). With a root response that returns manifest + index in one resource, the
  same budget is ≈ 3 KiB ⇒ **13.4 s**;
* a full **8 KiB site** is 30.6 s as a single blob, and more when sent as separate per-block
  resources (§6.5); a 16 KiB site is 58.7 s. Neither is "fetched in < 10 s" on `MEDIUM_FAST`.

So v0.8 states the target as: **index document ≤ 2 KiB; first paint ≤ 3.5 KiB (manifest + index);
≤ 15 s channel airtime at `MEDIUM_FAST`**, and treats the full bundle as a *cached background
operation* (opt-in, paced), not part of first load. The 8–16 KiB bundle target stays a site-size
target, not a load-time target. The owner should either accept this wording or ask for a smaller
root design (§11 item 1).

Retries, duty pacing and channel contention only make wall clock longer. `util::resource_pace_interval_ms`
paces chunk batches to the legal duty cycle ([`util.rs:229-250`](../../crates/openmesh-core/src/util.rs),
[PROTOCOL §9.3](../architecture/PROTOCOL.md#93-arq)); the "wall clock" column is the theoretical
minimum at a 10 % cap before retries.

### 6.5 First page vs bundle prefetch

Per-block resources are the price of page-granular caching: each resource pays its own manifest
message and ACKs. Computed for an 8 KiB site as 5 page blocks (46 chunks total + 5 manifests + ~15
ACKs = 66 frames): **≈ 40.3 s**, versus 30.6 s for the same bytes in one blob — about +30 %
overhead. That is accepted for v0.8 because it gives:

* single-page fetch (first paint does not transfer the whole site),
* per-page cache hits and instant navigation,
* a clean unit for v0.9 deltas (block-level updates).

Fetch strategy (v0.8):

1. **Root**: request/receive the manifest; verify signature, address and version.
2. **First page**: request/receive the index block; verify hash; render.
3. **Navigation**: every page the user opens is cached by the bridge; later opens of cached pages
   cost **0 airtime** (`ROADMAP §4.3` "cached navigation: instant (0 airtime)").
4. **Prefetch ("make available offline")** is an explicit, opt-in action that fetches the
   remaining pages. The UI shows the computed total airtime and the wall-clock cost at the active
   profile before starting, and the bridge paces the transfers
   ([`util.rs:244-250`](../../crates/openmesh-core/src/util.rs)). Default: off. A prefetch of the
   remaining ~12.5 KiB of a 16 KiB site is ≈ 46 s of channel airtime (computed, 76 frames), i.e.
   ≈ 7 min 44 s wall clock at 10 % duty — nobody should trigger that by accident.
5. Never fetch in the background, never fetch links from a page, never fetch "related" sites.

---

## 7. Addressing and UX

### 7.1 Address grammar

```
om://<site-key>/<page-path>        # canonical
om://<site-key>                    # normalizes to the manifest's index page
```

* `site-key` = 64 lowercase hex characters (§5.1). Uppercase input is normalized to lowercase;
  anything else is rejected with a plain-language error.
* `page-path` = 1–64 bytes, `/`-separated segments; each segment 1–32 characters from
  `[a-z0-9._-]`, must not start with `.`; no empty segments, no trailing slash, no `..`, no
  percent-encoding, no query or fragment in v1. Max address length is 64 + 6 + 1 + 64 = 135
  characters (computed).
* The index path is `index` (the manifest repeats it as `index`); `om://key` and `om://key/`
  normalize to it.
* `om:` is the only scheme accepted by the address bar. Pasting an `http(s)` URL produces "This
  is a mesh address bar; open web links in your browser" plus a help link — not a dead end.

### 7.2 In-app only

Browsers do not navigate unknown schemes, and v0.8 does **not** register an OS protocol handler
(that is a separate decision; a desktop handler would need packaging work and a security review).
The address is meaningful only inside an OpenMesh client:

* clicking/tapping an `om://` link in a message opens a confirmation ("Open this mesh site?") and
  never navigates the top-level browser document;
* no service worker, no `window.open`, no iframe host for page content; the renderer is a native
  React view in the app shell;
* the TUI (`pages browse`) renders the same semantic tree as text.

### 7.3 Provenance and verification UI

Every page surface shows, in beginner language:

* **"From site 3f9a2c10…"** (short form; full key in the site-info sheet);
* **"Checked"** when the manifest signature and every block hash verified against the address,
  **"Not checked"** when the copy came from an unverified source (should not happen in v0.8 —
  pages are only stored after verification — but the state exists for mirrors in v0.9, which are
  separate signed copies labelled by [pages-mirroring.md](pages-mirroring.md), never "verified as
  the source");
* **"Saved on this device / from your bridge"** vs **"fetched now"**, with the cached time;
* the author's `updated_ms` labelled "site says updated …" (author-claimed, §5.4);
* "Verified" MUST be explained once in the UI and help corpus as *signed by this site key*, not
  *safe content*.

Advanced mode adds the full key, manifest version, block ids, bytes, frames and the profile.

### 7.4 Beginner copy rules

Follows [ux-help-system §6](ux-help-system.md):

* second person, active voice, no "simply"/"just"; jargon defined on first use;
* numbers carry units and a comparison: "about 12 s of radio time — roughly 22 one-line text
  messages" (519 ms each, [Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes);
  computed);
* beginner copy never mentions CBOR, Ed25519, SHA-256, duty cycle, MTU, profile names, block ids;
  advanced mode always shows the exact values;
* every page action has a `HelpTip` and a help-topic link; every empty/error state offers a next
  action ([UX §1.5](ux-help-system.md));
* fetch progress uses the five normative radio link states from
  [UX §6.1](ux-help-system.md) (connected / virtual / connecting / reconnecting / disconnected),
  never a bare spinner.

### 7.5 Offline and cached states

| State | What the user sees |
| --- | --- |
| Cached, verified | Page renders; banner "Saved <time> · from site …"; 0 airtime. |
| Not cached, radio connected | Page placeholder with "Load page (≈ N s radio time)" and the profile-aware estimate; explicit action. |
| Not cached, radio disconnected | "Not saved yet. Connect the radio or open it again when you're in range." + retry + help link. |
| Site version newer than cache | Normal page render plus "This site has a newer version (v7 → v8). Update?" (explicit update action). |
| Signature/hash failure | Refuse to render; "This site's content failed its security check." + cached copy (if any) + help. |

---

## 8. Cache and storage semantics (v0.8)

### 8.1 Placement: bridge-only, explicit, quota-bounded

* **The durable page store lives in the bridge** (`<data-dir>/pages/`), next to the attachment
  store ([`attachments.rs`](../../crates/openmesh-bridge/src/attachments.rs) is the pattern:
  redb metadata + files on disk, atomic temp+rename, content-dedup). The page store has its own,
  much smaller caps (§8.3); the 32 MiB attachment cap ([`attachments.rs:15`](../../crates/openmesh-bridge/src/attachments.rs))
  does not apply to page blocks.
  Clients read pages over REST/WS; the web client keeps an in-memory/HTTP cache of pages it has
  rendered and MAY persist pages the user explicitly opened, but it is never the authority and
  never serves other nodes.
* **Repeaters do not cache pages in v0.8.** Opt-in repeater/room-server caching with flash
  quotas and LRU is a v0.9 deliverable ([ROADMAP v0.9](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks)).
* The bridge caches (a) sites it published, (b) sites pushed to it via flow B, (c) pages fetched by
  an explicit user action (flow C). It MUST NOT crawl, prefetch or mirror on its own.
* **Private pages are never cached silently.** Rule of thumb: blocks that arrived on the Public
  Mesh channel (whose PSK is published, [`public_channel.rs:1-13`](../../crates/openmesh-core/src/public_channel.rs))
  or were fetched for a public site are cacheable; blocks from any other channel or from a direct
  message are **private**. `pages.cache_private = false` is the default: private blocks live in
  memory for the session and are dropped on restart. If an operator sets it to true, private
  blocks go to a separate area, are listed in the cache UI and are clearable like any other page
  data. This is a privacy default, not a protocol property — the same trust boundary as messages
  applies ([ARCHITECTURE](../architecture/ARCHITECTURE.md)).

### 8.2 Layout and integrity

```
<data-dir>/pages/
  blocks/<sha256>.bin        # content-addressed block bytes, deduplicated
  sites.redb                 # per-site: key, version, body hash, manifest bytes, path→block,
                             # last_used_ms, pinned, private flag, byte counts
```

* Put path mirrors the attachment store: write temp file, fsync, rename; verify the hash before
  insert; if two sites share a block (identical bytes) store it once.
* A block is "live" only if a cached manifest references it. After a manifest update, unreferenced
  blocks become evictable immediately, with a short grace period for in-flight reads.
* `GET /api/pages/cache` (advanced-only UI) reports bytes, sites, blocks, evictions and the
  configured quota; eviction reasons are recorded as metadata (no page text).
* Clearing: `DELETE /api/pages/cache` with confirmation and `openmesh-cli pages cache clear`;
  confirmed factory reset also clears the page store (extend the existing reset path,
  [WEBSOCKET-API §5.1](../architecture/WEBSOCKET-API.md#51-confirmed-factory-reset-post-apiadminreset)). Private
  blocks are always cleared by factory reset.

### 8.3 Proposed quota defaults (chosen, not measured)

These are product defaults in this proposal; the owner must confirm them (§11 item 3). They are
not measurements and not derived from hardware.

| Setting | Proposed default | Effect (computed) |
| --- | --- | --- |
| Global page-store quota | 64 MiB | ≈ 4 096 × 16 KiB site bundles, or ≈ 512 sites with images; configurable `pages.max_bytes` |
| Per-site quota | 1 MiB | ≈ 64 × 16 KiB versions; protects the cache from one giant/hostile site |
| Max sites | 1 024 | bounds metadata, not payload |
| Eviction | LRU by `last_used_ms`, live blocks only; pinned/author sites exempt up to 25 % of the quota | deterministic, no eviction storms |
| Private cache | off (`pages.cache_private=false`) | session-only private pages |

Per-board-class defaults (repeater flash budgets, wear levelling) are deliberately **not** set in
v0.8: repeater caching is v0.9, and flash wear needs hardware data before a number is honest.

### 8.4 Deferred cache/storage items and milestones

| Deferred item | Milestone | What must be decided then |
| --- | --- | --- |
| Repeater / room-server page cache (opt-in, quotas, LRU, wear levelling) | v0.9 | per-board-class quotas from flash-write data; opt-in per site; size telemetry |
| Block-level deltas and version manifests (typical update: 100–800 B changed content, ≈1 KiB signed envelope) | v0.9 | delta encoding, request/version protocol, stale-block GC — contract: [pages-deltas.md](pages-deltas.md) (v0.9) |
| Site catalog / announce and discovery (so an address is not the only entry point) | v0.9 | [catalog/announce contract](pages-catalog.md): core format + fixture landed; bridge store/REST/WS, CLI and web discovery UI follow in the same milestone; entries are unverified hints, the signed manifest stays the only provenance |
| Android Compose renderer parity against the same fixtures | v0.9 | UniFFI surface for pages, fixture replay in the JVM suite |
| iOS SwiftUI renderer parity against the same fixtures | v1.2 (planned) | [ROADMAP §4.4 v1.2](../ROADMAP.md#v12--ios-client-swiftui--uniffi--ble), [ADR 0021](../adr/0021-ios-client.md) (Proposed); same schema and golden fixtures, no page-contract change |
| Image tiers inside bundles and profile-aware "load images" | v0.9 (this slice) | image block fetch UX, size/tier table reuse, per-image airtime labels — implemented as the v0.9 image policy, `image-site` fixture and `/block/:id` read |
| Backbone URL→OMPage mirroring, provenance labels, sanitisation, takedown | v0.9 | [ADR-0019](../adr/0019-openweb-mirroring.md); contract [pages-mirroring.md](pages-mirroring.md) |
| Signed WASM app bundles with a capability sandbox | v1.3 | [ADR-0020 (planned)](../adr/0013-openweb-pages.md#7-deferrals-and-owners) (threat model before any code) |
| Forms, declarative actions, feeds, NomadNet/Micron import | v1.3 | request payloads/permissions model; importer licence review |

---

## 9. Decisions for ROADMAP §7

| ROADMAP §7 item | Status in this proposal |
| --- | --- |
| **1. OMPage schema details (components, actions, feeds) and renderer parity policy** | **Resolved for static pages**: §4 defines the v1 block set and limits; §5 fixes JSON/CBOR and the signature; parity policy = one normative schema + golden fixtures in `content/pages/`, web is the reference renderer in v0.8, Android passes the same fixtures in v0.9, TUI renders the text subset. **Actions/feeds deferred** to the v1.3 apps arc (they need request payloads, permissions and state — [ROADMAP v1.3](../ROADMAP.md#v13--apps--interop)). |
| **2. Bundle size caps and cache quota defaults per board class** | **Partially resolved**: page/block caps follow the existing profile policy (§6.2); bridge quota defaults proposed in §8.3. **Board-class defaults deferred to v0.9** with the repeater cache, because flash wear data does not exist yet. |
| **3. Mirroring policy** | **Resolved by [ADR-0019](../adr/0019-openweb-mirroring.md)** (accepted 2026-12-15; implemented opt-in/off by default): opt-in URL→OMPage mirroring, text-only sanitisation, signed provenance, takedown and quotas; contract [pages-mirroring.md](pages-mirroring.md). ADR-0018 is the hardware-status-indicators decision. |
| **4. Cache placement (bridge / room server / repeater / all)** | **Resolved for v0.8**: bridge-only durable cache, clients cache only what they render, repeaters opt in during v0.9. Never a silent repeater cache. |
| **5. WASM app sandbox threat model before the v1.3 apps arc** | **Scoped out of v0.8** (non-goal). No executable content in pages; the sandbox threat model needs **ADR-0020 (planned)** before the v1.3 apps arc. Keep the mirroring decision ([ADR-0019](../adr/0019-openweb-mirroring.md)) and the sandbox decision separate; they have different review boundaries. |

Unresolved owner decisions are listed in §11.

---

## 10. What v0.8 adds, and what does not change

### 10.1 Code surfaces (proposed)

| Surface | Addition |
| --- | --- |
| `crates/openmesh-core/src/pages.rs` (new) | OMPage v1 types, limits, JSON↔canonical CBOR, path/address validation, block ids, manifest body/envelope, sign/verify using the existing Ed25519 identity, version/downgrade checks. IO-free, usable by bridge/CLI/FFI. |
| `crates/openmesh-bridge/src/pages.rs` (new) | Page store (§8), ingest on page-MIME resources, manifest verification, quotas/LRU, publish/pack ingest, request server rules (§6.3). |
| Bridge REST/WS | `GET /api/pages/authoring-key` (public site key only) and `POST /api/pages/sign` (confirm-gated signature over a canonical manifest body; never returns the seed), `POST /api/pages/publish` (bundle upload, token-authenticated, confirm-gated like other writes), `GET /api/pages/sites`, `GET /api/pages/sites/:key` (site metadata + page list), `GET /api/pages/sites/:key/page?path=<page-path>` (one page; query param keeps `/`-bearing paths unambiguous), `GET /api/pages/cache`, `DELETE /api/pages/cache`; WS events `page_site`, `page_fetch_progress`, `page_cache`. All routes must be added to `docs/api/openapi.json` (`scripts/check_openapi.py`). Additive event/command types only ([WEBSOCKET-API §7](../architecture/WEBSOCKET-API.md#7-versioning)). |
| `apps/web` | OMPage renderer using existing design tokens, address bar + site view, cached/live/offline states, provenance labels, explicit fetch + prefetch dialogs, HelpTips; no new runtime dependencies. |
| `apps/android` | v0.9 parity; v0.8 keeps the app working (page messages/resources ignored gracefully). |
| `crates/openmesh-cli` | `pages pack` (from a source dir to `.ompb`: canonical CBOR, hashes, signature, limit/cap checks per `--profile`; signs through the bridge authoring-key/sign routes when no TEST-ONLY key is present, and keeps the fixture key path for deterministic tests), `pages validate`, `pages publish` (to a local/remote bridge), `pages serve` (authoring preview server), `pages browse` (TUI), `pages cache` (list/clear). |
| MCP | v0.8 read tools `pages_get`/`pages_cache`, write tool `pages_publish` with `confirm: true`; `pages_mirror` deferred to v0.9 ([ADR-0019](../adr/0019-openweb-mirroring.md)). AI-NATIVE.md §1.1 and `docs/agents/mcp.md` must be updated in the same change (contract parity). |
| Docs/help | This document + ADR-0013; new help topic "Pages and sites" in `content/help/` + `index.json`; operator notes (cache quotas, private-page defaults) in the relevant guide. |

Authoring-key routes added for production packing:

| Method | Path | Result |
| --- | --- | --- |
| `GET` | `/api/pages/authoring-key` | `200` `{ "site_key": "<64 lowercase hex>", "algorithm": "ed25519" }` derived from the public key only; token required. |
| `POST` | `/api/pages/sign` | `200` `{ "site_key", "signature": "<base64 64-byte Ed25519>", "envelope": "<base64 canonical ManifestEnvelope>" }`; body `{ "confirm": true, "manifest_body": "<base64 canonical ManifestBody>" }`; `400` malformed/unsupported/limits/missing confirm, `401` unauthenticated, `409` site-key mismatch, `413` oversize. |


### 10.2 Tests, fixtures and gates

Golden **page fixtures** live under `content/pages/` and are replayable by Rust, web and (v0.9)
Android — they are *not* protocol vectors and must never be added to `protocol/vectors/`, which
is the OMP/1 byte contract.

| Fixture set | Purpose |
| --- | --- |
| `content/pages/fixtures/text-site/` | 5-page text site: manifest body/envelope, page blocks, expected semantic render tree |
| `content/pages/fixtures/all-blocks/` | Every v1 block type at the limits |
| `content/pages/fixtures/forward-compat/` | Unknown block type and unknown keys: renderer skips and counts, never fails |
| `content/pages/fixtures/limits/` | Over-limit page/blocks/paths must be rejected by the packer |
| `content/pages/fixtures/tamper/` | Bad signature, wrong site key, block-hash mismatch, version rollback, same-version equivocation, unknown format version |
| `content/pages/fixtures/text-safety/` | Control characters, bidi overrides, oversized fields, link-target rejection |
| `content/pages/fixtures/delta-site/` | v0.9 delta: v7→v8 with one changed page, embedded signed target manifest, one carried block, expected applied block set ([pages-deltas.md](pages-deltas.md)) |
| `content/pages/fixtures/image-site/` | v0.9 image tier: one deterministic 2×2 PNG asset (86 B), its signed manifest asset entry, one page with an `image` block, and expected page/asset hashes |

Fixtures are generated by reviewed, ignored regeneration tests (`OPENMESH_PAGES_REGENERATE=1`)
and checked in; changing expected bytes is a schema change that needs an ADR amendment and a
reviewed regeneration, like the protocol vector discipline but in its own directory.

Gates for v0.8:

1. `cargo test -p openmesh-core` — schema round-trip, canonical bytes, hashes, signature domain,
   tamper/downgrade cases, address and path validation.
2. Bridge tests — ingest, store dedup/atomicity, quotas/LRU, private-cache default, REST
   contract + `scripts/check_openapi.py`.
3. `pnpm --dir apps/web build` + web tests — every fixture renders the expected semantic tree;
   address parsing; provenance/cached/offline states; no external navigation.
4. CLI tests — `pages pack` is byte-deterministic; `--profile` cap rejection; publish round-trip
   against a demo bridge.
5. `python3 scripts/check_docs.py`, `scripts/check_help.py` (new topic and index entry).
6. `git diff --exit-code -- protocol/vectors` — vectors must be byte-identical; no regeneration.
7. Firmware host tests unchanged (no new vectors, no frame change).
8. Optional simulator scenario: publish a fixture site over the virtual transport and assert the
   fetcher reconstructs the same blocks; airtime accounting comes from the same `util` math, not
   a new claim.

### 10.3 What does not change

* **OMP/1 wire**: frame format, 240-byte MTU, headers, AEAD/AAD, dedup/TTL, announce layout,
  `PROTO_VERSION` — all unchanged. No migration note is needed because there is no wire change.
* **`protocol/vectors/`**: untouched, byte-identical. No `gen_vectors` run.
* **`ResourceKind` and `ResourceManifest`** ([PROTOCOL §9.1](../architecture/PROTOCOL.md#91-manifest)):
  no new kind, no new fields. Pages are `Attachment` + MIME.
* **Resource chunking/ARQ/pacing**, `MAX_RESOURCE_BYTES`, `util::max_attachment_bytes`: reused as
  is; pages are bounded by the same policy caps.
* **Firmware**: no change. It decodes resource manifests generically (kind and MIME, both already
  present for media) and forwards attachment payload bytes without interpreting them; the page
  MIMEs fit the existing 48-byte MIME buffer ([`om_messages.h:186-188`](../../firmware/lib/openmesh/include/openmesh/om_messages.h)).
* **Crypto**: no new primitive and no new dependency; Ed25519 + SHA-256 already in the workspace
  ([`crypto.rs`](../../crates/openmesh-core/src/crypto.rs)). One new **domain string**
  (`openmesh/v1/page-manifest`), specified here and in ADR-0013 as required.
* **Attachment MIME validation and `safe_inline_mime`**: unchanged; page MIMEs are non-inline.
* **Bridge trust model**: the bridge remains the local authority; pages do not add a new
  permission model, and writes stay behind the existing token/confirm/activity-log rules
  ([ADR-0010](../adr/0010-ai-native-and-beginner-ux.md),
  [ADR-0012](../adr/0012-remote-mcp-and-gateways.md)).

---

## 11. Sign-off decisions (resolved 2026-12-14)

The owner signed off on all ten items; these are now decisions recorded in
[ADR-0013 §9](../adr/0013-openweb-pages.md#9-owner-sign-off-2026-12-14):

1. **First-paint budget.** Index document ≤ 2 KiB; first paint ≤ 3.5 KiB (manifest + index) and
   ≤ 15 s channel airtime at `MEDIUM_FAST` (computed estimate). No root-block redesign; the
   8–16 KiB bundle is a background prefetch. ROADMAP §4.3 uses this wording.
2. **Flow C (pull)** ships in v0.8: explicit, rate-limited; default-on for public sites, off for
   private sites.
3. **Quota defaults.** 64 MiB global / 1 MiB per site / LRU / 1 024 sites / `pages.cache_private=false`.
   Per-board-class numbers remain v0.9.
4. **Private-page cache.** `pages.cache_private=false` (session-only) by default; enabling it is a
   global opt-in in v0.8, per-site opt-in deferred to v0.9.
5. **Site key encoding.** 64 lowercase hex (full 32-byte Ed25519 key). No shorter alphabet.
6. **Authoring key.** Node identity Ed25519 key by default; a dedicated encrypted `pages.key` may
   be added later, not required for v0.8.
7. **Request policy.** 1 request/s/sender, 60/min/sender, 20 s client timeout, serve-cached-only,
   no proxying.
8. **Deferral ADRs.** ADR-0019 = mirroring policy (v0.9); ADR-0020 = WASM sandbox (v1.3).
9. **MCP scope.** Read-only `pages_get`/`pages_cache` plus confirm-gated `pages_publish`; help topic
   "Pages and sites".
10. **Link activation.** Explicit confirmation before opening an `om://` link; no OS protocol
    handler in v0.8.

---

## 12. Quantitative claims and their sources

| Claim | Source |
| --- | --- |
| Frame payload 240 B; body ≤ 218 B; 22-byte header | [PROTOCOL §4](../architecture/PROTOCOL.md#4-frame-format) |
| 240 B frame = 611 ms (`MEDIUM_FAST`), 194 ms (`SHORT_FAST`), 13 509 ms (`LONG_SLOW`); 5 KiB ≈ 18 s | [PROTOCOL §9.4](../architecture/PROTOCOL.md#94-size-policy) |
| 5 KiB = 34 frames ≈ 17.8 s; 100-char text = 519 ms; small ACK ≈ 120 B / 335 ms; 8 s Opus ≈ 23.3 s | [PROTOCOL Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes) |
| 180-byte chunks; 24-chunk window; ACK every 8; RTO 3 s; 15 min retry budget | [PROTOCOL §9.2/§9.3](../architecture/PROTOCOL.md#92-chunks) |
| `MAX_RESOURCE_BYTES = 256 KiB` | [`engine.rs:139-141`](../../crates/openmesh-core/src/engine.rs) |
| Profile attachment caps 24 / 12 / 6 / 1.5 KiB; LONG_SLOW effective 1 080 B | [`util.rs:262-286`](../../crates/openmesh-core/src/util.rs) (computed from the function) |
| `EU868` duty cap 10 % | [`util.rs:146-153`](../../crates/openmesh-core/src/util.rs) |
| Page airtime table (§6.4) and bundle/delta numbers | Computed with `openmesh-cli airtime` (`util::lora_airtime_ms`, `frames = ceil(bytes/180)+4`, [`main.rs:507-570`](../../crates/openmesh-cli/src/main.rs)); conservative upper bounds |
| 100 KiB HTML page ≈ 5 min 50 s airtime / ≈ 58 min at 10 % | Computed from the same calculator (573 frames × 611 ms) |
| 8 KiB site as 5 block resources ≈ 40.3 s vs 30.6 s single blob | Computed (46 chunks + 5 manifests + ~15 ACKs = 66 frames) |
| Site bundle 8–16 KiB, update 100–800 B content (≈1 KiB envelope), index ≤ 2 KiB, cached nav 0 airtime | [ROADMAP §4.3](../ROADMAP.md#43-targets-measured-not-promised) |
| 32-byte key = 64 hex chars; 16-byte fingerprint = 32 hex chars | Computed (4 bits per hex character) |
| Bridge attachment cap 32 MiB; `att_` + 12 hex ids; MIME token rules; non-inline SVG | [`attachments.rs:15`](../../crates/openmesh-bridge/src/attachments.rs), [:60-103](../../crates/openmesh-bridge/src/attachments.rs), [:179](../../crates/openmesh-bridge/src/attachments.rs) |
| 72-byte public identity / Ed25519 + X25519 | [`crypto.rs:75-82`](../../crates/openmesh-core/src/crypto.rs), [glossary](../glossary.md) |
| Public Mesh PSK is deliberately published (no confidentiality) | [`public_channel.rs:1-13`](../../crates/openmesh-core/src/public_channel.rs) |
| Quota defaults (64 MiB / 1 MiB / 1 024 sites) | **Chosen product defaults in this proposal**, not measurements; computed capacity noted inline; owner sign-off §11 item 3 |
