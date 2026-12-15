# OpenWeb mirroring (URL → OMPage) — v0.9 contract

**Status:** accepted 2026-12-15 (ADR-0019, all recommended defaults); implemented as an
opt-in, off-by-default bridge feature · **Applies to:** `openmesh-core` (optional manifest `mirror`
field), `openmesh-bridge` (fetch client, sanitizer, mirror key/state, publish/refresh, REST/CLI),
`apps/web` (provenance labels and mirror states), `content/pages/fixtures/mirror-html/` (golden
fixtures), `docs/api/openapi.json` (implementation slice only), `content/help/` and
`docs/guides/pages.md` (implementation slice only).
**Decision record:** [ADR-0019](../adr/0019-openweb-mirroring.md) (accepted 2026-12-15).
**Related:** [pages.md](pages.md) (v0.8 OMPage contract — unchanged except one additive optional
manifest key), [pages-deltas.md](pages-deltas.md) (v0.9 deltas — reused for updates),
[ADR-0013](../adr/0013-openweb-pages.md) (v0.8 pages decision), [ADR-0009](../adr/0009-backbone-mode.md)
(always-on host), [ADR-0014](../adr/0014-identity-seed-encryption-at-rest.md) (key material at
rest), [PROTOCOL.md §9](../architecture/PROTOCOL.md#9-resources-images-voice-notes-long-text)
(resources), [BACKBONE.md](../architecture/BACKBONE.md), [ARCHITECTURE.md](../architecture/ARCHITECTURE.md),
[ux-help-system.md](ux-help-system.md), [NomadNet bridge research §6–§7](../research/nomadnet-bridge.md#6-nomadnet-page-and-file-proxy)
(prior art, not code to copy).

> Goal: let an operator turn a small, explicit list of public HTTPS pages into **one signed,
> text-only OMPage site** that readers can cache and read offline, with a visible "Mirrored copy"
> label and signed provenance. Mirroring is **opt-in, operator-curated and removable**. It is not
> a browser, proxy, crawler or search engine. No OMP/1 frame, `ResourceKind`, resource field,
> vector or firmware change is involved.

This document is the implementation contract. It is a proposal until the owner confirms the
items in §13. ADR-0019 records the decision and threat model; this document records the details.

---

## 1. Scope, terms and non-goals

### 1.1 Terms

| Term | Meaning |
| --- | --- |
| **Mirror** | The bridge feature that fetches a configured HTTPS page, converts it to OMPage, and publishes the copy as a signed site. |
| **Mirror site** | The one OMPage site (one site key) a bridge maintains for its mirrored pages. v0.9 allows one mirror site per bridge, 1–4 pages. |
| **Mirror key** | The Ed25519 key that signs the mirror site's manifests. It is dedicated to the mirror site, stored encrypted at rest, and is **not** the node identity key and **not** a source key. |
| **Mirror entry** | One configured source URL mapped to one OMPage page path, with its own refresh interval and enabled flag. |
| **Source URL** | The configured `https://` address of one page. It is public provenance: v0.9 requires no userinfo, query string or fragment. |
| **Sanitizer profile** | The normative mapping from HTML to OMPage blocks. v0.9 profile id: `omp-mirror-html/1` (text only). |
| **Provenance** | Signed attribution of a mirrored page: the mirror operator label, sanitizer profile and source URL. It is not a claim that the source authored the OMPage copy. |
| **Authored page** | A page published by this bridge (or another author) under the author's site key. Not a mirror. |
| **Example content** | Demo mode / checked-in fixture content, labelled "Example" and never presented as authored or mirrored. |
| **Checked copy** | The manifest signature and every block hash verified against the mirror site key. It does **not** mean the source is correct, current or safe. |

### 1.2 Mirroring vs caching

| Property | v0.8 page cache / flow B/C | v0.9 mirroring |
| --- | --- | --- |
| Where bytes come from | An existing signed OMPage site (author, peer, publish) | A configured HTTPS page |
| Who signed the manifest | The original site key | The mirror operator's dedicated mirror key |
| Content identity | Preserved exactly (signature/hash) | A new text-only OMPage representation |
| Discovery | The `om://` address | The mirror site's `om://` address (operator publishes it) |
| Trust statement | "Signed by this site key" | "Signed by this mirror key; copied from <source>" |
| Removal | Cache eviction / clear | Mirror entry removal / purge |

Mirroring a **signed OMPage site** is not a use case: that is caching or re-serving, and it must
keep the original site key and signature. A mirror always creates a new site with a new key.

Mirroring is a fourth, **operator-configured** content source. It does not relax the v0.8 rule
that the bridge "MUST NOT crawl, prefetch or mirror on its own"
([pages.md §8.1](pages.md#81-placement-bridge-only-explicit-quota-bounded)): there is no automatic
discovery, no link following, and no reader-triggered mirror creation.

### 1.3 Non-goals for v0.9

* A general web proxy, browser, headless renderer, crawler, sitemap ingest or search index.
* JavaScript, CSS, HTML passthrough, SVG documents, iframes, forms, actions, WASM or any
  executable content in a mirrored page.
* Mirroring images, audio, video or binary downloads (text only; image tiers are separate).
* Mirroring a source under the source's identity, reusing source logos/branding as official, or
  claiming the source authored the OMPage copy.
* Private/intranet URLs, credentials, cookies, query strings, non-HTTPS URLs, or content the
  operator has no right to rehost.
* A public mirror directory, a remote deletion protocol, or a guarantee that peers delete a
  cached copy.
* Any OMP/1 wire, `ResourceKind`, `ResourceManifest`, `PROTO_VERSION`, `protocol/vectors/`,
  firmware, or OMPage block-set/limit/signing-domain change.
* Any REST/WS/CLI/MCP implementation in this docs-only change. §11 lists the slices.

### 1.4 One mirror site, four pages

v0.9 deliberately fixes the product shape:

* **One mirror site per bridge.** The mirror site has one key and one manifest version
  history. A second mirror site requires another bridge/key and is out of scope.
* **At most four mirror entries / pages.** The OMPage schema allows eight pages
  ([pages.md §4.2](pages.md#42-block-types-and-limits)), but signed provenance competes with the
  manifest's 2 KiB hard cap. Four is the v0.9 default; the packer still enforces the 2 KiB hard
  cap and fails closed rather than dropping provenance.
* **At least one entry is the `index` page.** The operator chooses the paths; they are not
  derived from URLs, so a source URL change does not silently move a page.
* **One source URL per page.** No crawling, no per-page link following, no multi-page split.

---

## 2. Configuration and opt-in

### 2.1 File and defaults

Mirror configuration is operator policy, not secret, but it contains source URLs and the
allowlist. Store it in `<data-dir>/pages-mirror.json` (mode 0600, created only when mirroring is
configured), following the `mcp-http.json` / `gateways.json` / `backbone-links.json` pattern.

```json
{
  "version": 1,
  "enabled": false,
  "operator": "oslo-backbone",
  "contact": "",
  "allow_hosts": ["example.org", "www.example.org"],
  "entries": [
    {
      "id": "trail-notes",
      "path": "index",
      "source_url": "https://example.org/trails/notes",
      "enabled": true,
      "refresh_s": 86400
    }
  ],
  "limits": {
    "max_pages": 4,
    "max_source_bytes": 262144,
    "max_output_bytes": 4096,
    "timeout_ms": 20000,
    "max_redirects": 3,
    "max_concurrent_fetches": 2,
    "min_refresh_s": 900,
    "default_refresh_s": 86400,
    "max_versions": 2,
    "manual_refresh_min_interval_s": 60,
    "max_manual_refreshes_per_hour": 10,
    "takedown_grace_days": 30,
    "pin": true
  }
}
```

| Key | Default | Rationale |
| --- | --- | --- |
| `enabled` | `false` | Opt-in. No fetch on upgrade, startup or config default. |
| `operator` | bridge name | Display label in signed provenance and UI; 1–64 characters, no controls/bidi. |
| `contact` | `""` | Optional contact string in the fetcher `User-Agent`; 0–128 characters, never a secret. |
| `allow_hosts` | `[]` | Required allowlist of exact lowercase hostnames; no wildcard, no default. |
| `entries[].id` | — | Stable audit/config id, `[a-z0-9][a-z0-9_-]{0,39}`. |
| `entries[].path` | — | OMPage page path (pages.md §7.1); unique; one must be `index`. |
| `entries[].source_url` | — | `https`, port 443, no userinfo/query/fragment, ≤ 256 bytes, host in `allow_hosts`. |
| `entries[].enabled` | `true` | Per-entry stop without deleting history. |
| `entries[].refresh_s` | `default_refresh_s` | Must be ≥ `min_refresh_s`; scheduler jitter ±10 %. |
| `max_pages` | `4` | v0.9 product cap; schema hard limit is 8. Values above 4 are rejected; the setting may only lower the cap. |
| `max_source_bytes` | `262144` (256 KiB) | Bounds parser memory and source load; see §3.4. |
| `max_output_bytes` | `4096` (4 KiB) | Text-only page size; clamped by the target profile cap (§3.5). |
| `timeout_ms` | `20000` | Whole fetch deadline (connect + headers + body); matches the flow-C client timeout precedent. |
| `max_redirects` | `3` | Bounds redirect chains; each hop is revalidated. |
| `max_concurrent_fetches` | `2` | Bounds bridge CPU/network; one in-flight per entry. |
| `min_refresh_s` | `900` (15 min) | Hard floor; prevents a refresh loop. |
| `default_refresh_s` | `86400` (24 h) | Polite default for public sources. |
| `max_versions` | `2` | Current + previous manifest record (metadata) for diagnostics; blocks GC normally. |
| `manual_refresh_min_interval_s` | `60` | Prevents manual-refresh hammering. |
| `max_manual_refreshes_per_hour` | `10` | Global manual-refresh budget. |
| `takedown_grace_days` | `30` | Courtesy window for a staged takedown version; see §7.4. |
| `pin` | `true` | Mirrored sites are operator content, not LRU filler; counts against the 25 % pinned exemption. |

These values are **proposed limits**, not measurements. They exist so an operator cannot
accidentally turn a bridge into a crawler, and so a hostile source cannot exhaust memory, disk or
channel time. The owner confirms them in §13.

### 2.2 Validation

At load and on every update, the bridge MUST reject the whole config (and keep the previous
working config) if any of these conditions is true:

1. `version` ≠ 1; unknown top-level keys are ignored, malformed known keys are an error.
2. `enabled=true` with empty `allow_hosts` or no enabled entries.
3. More than `max_pages` entries, `max_pages > 4`, duplicate `id`, duplicate `path`, or no
   `path == "index"`.
4. A `path` that fails the OMPage path grammar ([pages.md §7.1](pages.md#71-address-grammar)).
5. A `source_url` that is not `https`, uses a port other than 443, contains userinfo, `?` or `#`,
   exceeds 256 bytes, or has a host not exactly present in `allow_hosts` (lowercase, no trailing
   dot).
6. A `refresh_s` below `min_refresh_s`.
7. `max_output_bytes` greater than 24 KiB (the largest documented profile cap). The publisher
   still clamps to the **configured** profile's effective cap at pack time; on `LONG_SLOW` the
   default 4 KiB is clamped to 1 080 B with an explicit truncation callout, not a config error.
8. `max_versions > 2` (v0.9 retains at most two manifest records).

Host resolution and private-address checks happen at fetch time, not config time (DNS can
change).

### 2.3 Opt-in proof

The bridge MUST NOT make a mirror HTTP request unless **all** are true:

* `enabled=true`;
* the entry exists and `enabled=true`;
* the config passed validation;
* the request is either (a) the explicit initial fetch scheduled after enabling, (b) a scheduled
  refresh whose `last_checked_ms` is older than `refresh_s`, or (c) an explicit, rate-limited
  manual refresh.

No `om://` link, page content, announce, discovery record or incoming request can create a
mirror entry or trigger a fetch. There is no arbitrary-URL fetch endpoint.

### 2.4 Mirror key lifecycle

* **Key file:** `<data-dir>/pages-mirror.key` (mode 0600), generated with the OS CSPRNG on first
  enable. Stored like the identity seed: sealed in the ADR-0014 XChaCha20-Poly1305 envelope when
  an operator key file is configured. Without an operator key, the bridge MUST refuse to create
  a new mirror key (fail closed) rather than add a second plaintext secret. The legacy plaintext
  identity fallback is not extended to mirrors.
* **Public key:** the mirror site key, 32-byte Ed25519, shown as 64 lowercase hex. It is exposed
  via the future `GET /api/pages/mirror` as a public value; the seed is never returned or logged.
* **Dedicated:** the mirror key is not the node identity key used by `pages pack` / authored
  sites. One Ed25519 key cannot hold two conflicting manifests; using the same key for authored
  and mirrored sites would create rollback/equivocation against itself.
* **Rotation:** replacing the key creates a **new mirror site address**. It is not a version
  bump. The old site remains cached until the operator removes/purges it; peers that have the old
  copy keep it. The UI must say this when rotating.
* **Deletion:** removing the last mirror entry and purging the site does not automatically
  delete the key; the operator can reuse it for a new mirror site (new version history) or
  rotate. The version counter is retained with the key (§6.3).

---

## 3. Source fetch policy

### 3.1 URL policy

A source URL MUST satisfy all of the following. Anything else is rejected at config validation
and again before each request/redirect:

| Rule | Value |
| --- | --- |
| Scheme | `https` exactly; no `http`, `file`, `data`, `ftp`, `ws(s)` |
| Port | 443 (default); no explicit non-443 port |
| Userinfo | None (`https://user:pass@…` rejected) |
| Query | None; a URL with `?` is rejected (query strings often carry tokens/ids and would be published in signed provenance) |
| Fragment | None in config; page-internal `#fragment` links are handled by §4.6 |
| Host | ASCII/punycode, lowercase, exact match in `allow_hosts`; no wildcard, no trailing dot |
| Length | ≤ 256 bytes canonical string |
| Path | Absolute path beginning `/`; UTF-8 percent-encoded as needed; no `..` traversal after decoding |
| Address family | All resolved A/AAAA addresses must be global unicast; reject loopback, private, link-local, CGNAT, multicast, broadcast, unspecified, documentation/test ranges and IPv4-mapped private addresses |
| TLS | Certificate verification against the hostname; no pinning; no client certificate |

The allowlist is per mirror site, not per entry: every entry and every redirect target must be
listed. A redirect to a different host is allowed only when that host is already in
`allow_hosts`; it never broadens the allowlist.

### 3.2 SSRF and network rules

The fetcher is a potential SSRF primitive. It MUST:

1. Resolve the hostname immediately before connecting, and reject if **any** returned address
   is not global unicast. (Fail closed; do not pick a "good" address and ignore a private one.)
2. Connect only to the checked addresses; set the `Host` header and TLS SNI to the configured
   hostname. Re-check the peer address after connect where the HTTP client exposes it.
3. Re-run the full URL + address checks after every redirect.
4. Ignore `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY`; no proxy is used, because a
   proxy would bypass the address checks.
5. Never follow a redirect to a non-HTTPS URL, a non-443 port, a userinfo URL, a URL with a
   query/fragment, or a host outside the allowlist.
6. Never send credentials: no `Authorization`, `Proxy-Authorization`, `Cookie`, `Referer`,
   client certificate, `.netrc`, HTTP auth challenge response or form login.

### 3.3 Request shape

```http
GET <path> HTTP/1.1
Host: <host>
Accept: text/html, application/xhtml+xml;q=0.9
Accept-Encoding: identity
User-Agent: openmesh-mirror/<version> (+<contact>)
Connection: close
```

* Conditional GET after the first successful fetch adds `If-None-Match: <stored ETag>` and/or
  `If-Modified-Since: <stored Last-Modified>`.
* `Accept-Encoding: identity` avoids decompression bombs. If the server nevertheless returns a
  `Content-Encoding` other than `identity`, the fetch fails with `unsupported_content_encoding`
  rather than decompressing unbounded data.
* `contact` is optional and appears only in the `User-Agent`; it must never be a token or a
  private address.

### 3.4 Response and size caps

| Check | Rule |
| --- | --- |
| Status | `200` for a normal fetch; `304` only for a conditional fetch; `301/302/303/307/308` are redirects (≤ 3); other `3xx`, `4xx`, `5xx` are failures |
| Retries | No retry in the same run; the next scheduled run is the retry. Honour `Retry-After` up to 24 h, capped by the next normal schedule |
| Content-Type | `text/html` or `application/xhtml+xml`, optional `charset`; anything else is `unsupported_content_type` (no PDFs, images, JSON, plain text) |
| Charset | UTF-8 by default; a declared known charset is decoded; unknown/unsupported charset fails closed rather than guessing |
| Body cap | 256 KiB encoded **and** 256 KiB decoded (identity encoding means they are the same); reject `Content-Length` over the cap before reading; stream-abort at the cap |
| Deadline | 20 s total from connect start through last body byte; a stalled read fails |
| Redirects | ≤ 3; each hop revalidated; no method change (always GET) |
| Source load | One in-flight request per entry, ≤ 2 global; conditional GET; 24 h default; scheduler jitter ±10 % |

The 256 KiB source cap is a **proposed HTTP fetch cap**, not the OMP `MAX_RESOURCE_BYTES = 256
KiB` receiver guard ([`engine.rs:139-141`](../../crates/openmesh-core/src/engine.rs)); the two
numbers are independent. The 20 s deadline follows the existing flow-C client timeout
([pages.md §6.3](pages.md#63-distribution-and-fetch-flows)) and the NomadNet page-proxy design's
`page_timeout_s = 20` precedent ([research §8.3](../research/nomadnet-bridge.md#83-configuration-gateway-toml)),
but it is a mirror choice, not a v0.8 protocol rule.

### 3.5 Output size vs the profile cap

The sanitizer's output is an OMPage document. It MUST satisfy the v0.8 document limits
(≤ 64 blocks, text/table limits, [pages.md §4.2](pages.md#42-block-types-and-limits)) and the
target profile's effective `util::max_attachment_bytes(profile, region)`
([pages.md §6.2](pages.md#62-block-sizing-against-the-profile-caps)). The effective mirror output
cap is:

```
effective_max_output = min(config.max_output_bytes, util::max_attachment_bytes(profile, region))
```

The 4 KiB default is deliberately above the v0.8 **2 KiB index target** (a target, not a hard
limit) because a mirrored article needs more text than a hand-authored index page. The hard
ceiling remains the profile cap; the UI labels the larger page and its computed cost. With the
default 4 KiB and the documented caps:

| Profile | Effective `max_attachment_bytes` | Effective mirror output cap | Computed channel airtime (heuristic) |
| --- | --- | --- | --- |
| `SHORT_TURBO` / `SHORT_FAST` | 24 KiB | 4 KiB | ≈ 2.6 s / ≈ 5.2 s |
| `MEDIUM_FAST` | 12 KiB | 4 KiB | ≈ 16.5 s |
| `LONG_FAST` | 6 KiB | 4 KiB | ≈ 55 s |
| `LONG_SLOW` | 1 080 B | **1 080 B** | ≈ 2 min 15 s (clamped) |

The airtime figures are **computed** with the repository's conservative heuristic
`frames = ceil(bytes / 180) + 4`, each frame at the profile's full-frame time
([pages.md §6.4](pages.md#64-airtime-computed-estimates-and-the-honest-restatement)); they are
upper bounds before retries and duty pacing, not measurements. The `MEDIUM_FAST` 4 KiB figure is
27 frames × 611 ms ≈ 16.5 s; the 2 KiB index target stays ≈ 9.8 s
([pages.md §6.4](pages.md#64-airtime-computed-estimates-and-the-honest-restatement)). The UI MUST
show the computed estimate before a reader prefetches a mirrored site.

On `LONG_SLOW`, a 1 080 B page is a short text page; the mirror UI must say so and the operator
should not mirror long articles for that profile. The sanitizer truncates explicitly (§4.9); it
never silently emits an over-cap document.

---

## 4. HTML → OMPage sanitization profile `omp-mirror-html/1`

### 4.1 Pipeline

1. **Decode** the response body with the declared charset (UTF-8 default); invalid bytes are a
   fetch error, not a guess.
2. **Parse** with a bounded HTML5 tokenizer/tree builder. The parser MUST NOT execute scripts,
   load external resources, resolve CSS or fetch anything. Limits: ≤ 100 000 nodes and ≤ 64
   nesting depth; exceeding either stops parsing, keeps the blocks produced so far, and sets
   `truncated=true`.
3. **Drop non-content subtrees** (see §4.3).
4. **Map** allowed elements to OMPage blocks (§4.2).
5. **Normalize text** (§4.4).
6. **Enforce limits** and insert the mandatory provenance callout and, if needed, the explicit
   truncation callout (§4.9).
7. **Encode** canonical CBOR exactly as a v0.8 packer would ([pages.md §4.4](pages.md#44-json-and-canonical-cbor)).
   The same source bytes, profile id and limits MUST produce the same page bytes and block id.

The sanitizer does not need to be a browser; it needs to be a **deterministic, bounded mapping**.
The implementation may use an existing HTML tokenizer library only after licence review and a
`NOTICE` entry; it must not be a component that can execute content.

### 4.2 Allowed elements → blocks

| HTML | OMPage output | Rules |
| --- | --- | --- |
| `h1`, `h2`, `h3`, `h4` | `heading` level 1–4 | Text ≤ 120; no empty headings |
| `h5`, `h6` | `paragraph` | Preserve text; do not invent a deeper heading level |
| `p`, `div`, `section`, `article`, `main`, `header`, `address` | `paragraph` | Transparent containers; merge adjacent text where sensible |
| `nav`, `footer`, `aside` | dropped | Boilerplate by default; diagnostics count |
| `ul`, `ol` | `list` | ≤20 items, each ≤200; nested lists are flattened in document order; duplicates are not invented |
| `li` | list item | Text of the item; nested list items follow the parent list's items |
| `blockquote` | `quote` | Text ≤1 000 |
| `pre` | `code` | Text ≤2 000; language from `class="language-<x>"` sanitized to `[A-Za-z0-9_+-]` ≤16, else empty |
| `code` (inline) | paragraph text | Plain text; no code block |
| `table` | `table` | 2–4 columns, 1–16 rows, cells ≤120; see §4.7 |
| `caption` | `paragraph` | Before the table |
| `hr` | `divider` | — |
| `br` | `\n` in the current text block | — |
| `a` | `link` or text | See §4.6; never `http(s)` in `link.to` |
| `figure`, `figcaption` | `paragraph` for caption | The image itself is dropped |
| `img` | `paragraph` `[Image: <alt>]` | Alt ≤160; no fetch, no image block; empty alt is dropped |
| `dl`, `dt`, `dd` | `paragraph` each | No definition block in v1; term and definition stay as text in order |
| `details`, `summary` | `paragraph` summary, then body text | Flattened; no interactive state |
| `strong`, `b`, `em`, `i`, `u`, `s`, `small`, `mark`, `span`, `abbr`, `cite`, `time`, `dfn`, `kbd`, `samp`, `var`, `sub`, `sup`, `del`, `ins` | inline text | No spans in OMPage v1; formatting is dropped, text kept |
| Unknown/custom elements | transparent text | Element dropped, child text kept; diagnostics count. Never abort the page. |

### 4.3 Dropped content (active, interactive, media)

These are dropped **with their subtree** unless stated otherwise:

* `script`, `style`, `template`, `noscript`, `iframe`, `object`, `embed`, `svg`, `canvas`,
  `video`, `audio`, `source`, `track`, `map`, `area`, `picture`, `frame`, `frameset`.
* `form` element: the form wrapper is dropped but text outside controls is kept. Interactive
  controls `input`, `button`, `select`, `option`, `optgroup`, `textarea`, `datalist`, `output`,
  `progress`, `meter` are dropped with their contents. No action/URL/field is ever fetched or
  represented.
* `link`, `meta`, `base`, `title`, `head`: not rendered. `<title>` is used only for the page
  title (§4.8). `<base href>` MUST NOT affect link resolution; resolve against the source URL.
* Event-handler attributes (`on*`), `style` attributes, `srcset`, `ping`, `formaction`, `xlink:*`
  and all unknown attributes are ignored. CSS is never interpreted; a node hidden only by CSS
  may still contribute text, which is acceptable for a text mirror.
* Nodes with the `hidden` attribute or `aria-hidden="true"` are dropped. Do not parse CSS to
  find other hidden nodes.
* `data:`, `blob:`, `javascript:`, `file:`, `ftp:` URLs anywhere are never fetched or emitted as
  links.

### 4.4 Text rules

The output follows the OMPage v1 text rules ([pages.md §4.3](pages.md#43-text-rules)):

* valid UTF-8, normalized to NFC for deterministic output (pages.md recommends NFC; the mirror
  makes it normative so the same source always produces the same bytes);
* no C0 controls except `\n` and `\t`; no C1 controls; no `U+0000`;
* remove bidi control characters (`U+202A`–`U+202E`, `U+2066`–`U+2069`) and zero-width direction
  marks (`U+200E`, `U+200F`, `U+061C`); convert `U+2028`/`U+2029` line/paragraph separators to
  `\n`;
* decode HTML entities, collapse runs of whitespace to one space inside paragraphs, preserve
  deliberate line breaks from `<br>`/`<pre>`, and trim leading/trailing whitespace;
* page text is data, never markup. The renderer MUST NOT pass it to `innerHTML`,
  `dangerouslySetInnerHTML`, `v-html`, `WebView.loadData` or any equivalent;
* no automatic link detection: a bare `https://…` in text stays plain text.

### 4.5 Block and text limits

Every block is checked against the v1 limits before encoding. Over-limit text is truncated at a
UTF-8 character boundary, the block is marked in diagnostics, and `truncated=true`. Empty blocks
are omitted. The 64-block page limit counts the provenance callout and any truncation callout.

### 4.6 Links: internal rewrite, external text, `om://` preservation

`link.to` in OMPage v1 may be a same-site page path or an `om://` address; an `http(s)` target is
a pack error and is never emitted ([pages.md §4.6](pages.md#46-links-images-and-prohibited-content)).
The mirror therefore applies these rules to every `<a href>`:

1. **Resolve** the href against the source URL (ignore `<base>`). Fragments are separated and
   never put in `link.to`.
2. **Same mirror site:** if the resolved URL (without fragment) exactly matches another
   configured entry's canonical source URL, emit a `link` block with `to` = that entry's page
   path. The fragment is dropped (OMPage v1 has no anchors); diagnostics note it.
3. **`om://` source:** if the href is already a valid `om://<site-key>/<path>` and passes the v0.8
   address validation, preserve it as a `link` block. This lets a source page link to a
   mesh-native page without the mirror inventing a target.
4. **External `https`:** emit a `paragraph` with the link label plus `external link: <host><path>`
   (query and fragment omitted; path truncated to keep the paragraph ≤1 000 chars). This is
   plain text, not a clickable link; the reader can copy it. The mirror never auto-opens it.
5. **Other schemes** (`mailto:`, `tel:`, `javascript:`, `data:`, `blob:`, `file:`, `ftp:`): keep
   the label as plain text, drop the target, and add the target to diagnostics `blocked_links`.
6. **Same-page `#fragment`:** text only; no self-link that does nothing.
7. **Unresolvable/oversized:** label text only; diagnostics `blocked_links`.

The mirror site's own address is `om://<mirror-site-key>/<path>`. The UI shows it as the page's
address; the page text does not need to repeat it. If a source page links to another mirrored
page, the rewrite is site-relative, so the address remains correct if the mirror key changes and
the whole site is republished (the path is stable by config).

### 4.7 Tables

* 2–4 columns: fewer than 2 becomes a `list` of cell texts; more than 4 keeps the first 4 and
  marks truncation.
* 1–16 rows: more rows are dropped after 16 and marked.
* Cells are text ≤120; over-limit cells are truncated and marked.
* A row with missing cells is padded with empty cells; a row with extra cells is truncated.
* `th` is treated as a cell (no header styling in v1). `thead`/`tbody`/`tfoot` are transparent.

### 4.8 Title and page path

* The page title is the sanitized `<title>` text, else the first `h1`, else `<host><path>`;
  ≤120 characters. It is the manifest `page-entry.title`.
* The page path comes from the entry's `path`, not from the URL. Paths are unique and one is
  `index`; the operator controls them.

### 4.9 Explicit truncation, not silent truncation

pages.md is strict: a page that does not fit is a pack error, never silent truncation
([pages.md §6.2](pages.md#62-block-sizing-against-the-profile-caps)). The mirror keeps that
spirit with an **explicit** truncation state:

1. The first block of every mirrored page is the mandatory provenance callout (§5.6). Reserve
   it before adding content.
2. If the output exceeds `effective_max_output`, drop trailing content blocks until it fits.
3. Append a final `callout` (`variant: "warning"`, title "Shortened copy") saying the page was
   shortened to fit the mesh and that the source has the full page.
4. If even the provenance callout + one content block + truncation callout cannot fit, the
   refresh fails with `output_too_large`; the previous version stays.
5. Diagnostics record `truncated: true`, the dropped block count and the reason, in bridge
   metadata (not page text).

The resulting page is valid, signed and visibly incomplete. It is never presented as complete.

### 4.10 Determinism and fixtures

The mirror fixtures will live under `content/pages/fixtures/mirror-html/` (not
`protocol/vectors/`):

| Fixture | Purpose |
| --- | --- |
| `text-article/` | Title, headings, paragraphs, list, quote, code, links; expected OMPage bytes and block id |
| `dropped-active/` | Scripts, styles, forms, iframe, SVG, event handlers, `javascript:`/`data:` links: no leakage |
| `tables/` | 1/2/4/6 columns, 0/1/16/20 rows, over-limit cells; expected list/truncation |
| `links/` | Same-site rewrite, `om://` preserve, external text, blocked schemes, fragments |
| `limits/` | 64 blocks, over-limit text, >4 KiB output: explicit truncation callout |
| `text-safety/` | Bidi/control characters, entities, CRLF, decomposed Unicode, long unbroken strings |
| `provenance/` | Mandatory callout first, correct source host/operator, v0.8-reader fallback |

Changing expected bytes is a profile/schema change: bump the profile id, review the fixtures, and
amend the ADR. The default test run writes nothing.

---

## 5. Signing, manifest provenance and no impersonation

### 5.1 One signing domain, one new optional key

The mirror is a normal OMPage v1 site. It uses the existing signature domain:

```
signature = Ed25519(mirror_sk,
              "openmesh/v1/page-manifest" || SHA-256(body_bytes))
```

No `openmesh/v1/page-mirror`, no second signature, no new crypto primitive. The mirror key is a
normal Ed25519 key (§2.4). The **only** schema addition is an optional `mirror` key in the
manifest body, after `assets`, covered by the body hash and therefore by the existing signature.
Manifests without the key are byte-identical to v0.8; v0.8 readers ignore an unknown key and
still verify the signature and blocks (the repository already tests this tolerance:
[`pages.rs`](../../crates/openmesh-core/src/pages.rs) test
`manifest_unknown_keys_are_tolerated_by_verifiers`).

```cddl
; ManifestBody v1, additive optional key (pages.md §5.2 order preserved)
page-manifest-body = {
  v:          1,
  site:       bstr .size 32,              ; the mirror site key, never the source
  version:    uint,
  updated_ms: uint,
  index:      tstr,
  channel?:   bstr .size 8,
  pages:      [* page-entry],
  assets:     [* asset-entry],
  mirror?:    mirror-map,                 ; only on mirror manifests
}

mirror-map = {
  operator:  tstr,                        ; 1..64 display characters
  sanitizer: tstr,                        ; 1..32, "omp-mirror-html/1"
  pages:     [* mirror-page],             ; exactly one per page-entry, sorted by path
}

mirror-page = {
  path:       tstr,                       ; matches a page-entry.path
  source_url: tstr,                       ; https, <=256 B, no userinfo/query/fragment
}
```

Rules:

* `mirror.pages` has exactly one entry per `pages` entry, same `path` set, no duplicates,
  sorted by path (UTF-8 byte order). A missing or extra entry is a malformed manifest.
* `operator` and `sanitizer` are text; controls/bidi are rejected by the normal text rules.
* `source_url` is the canonical configured URL. It is **public provenance**: no credentials, no
  query, no fragment. It is not a clickable URL in the page.
* The encoded `mirror` map is ≤ 1 024 bytes and the whole body is ≤ 2 048 bytes. The map cap is
  a budget, not a guarantee: the packer also enforces the body cap and fails closed
  (`manifest_too_large`) if a body with long titles/URLs does not fit; it never drops the map or
  shortens the URL silently. Four pages and 256-byte URLs keep typical mirror manifests inside
  the budget; an operator with four maximum-length URLs may need fewer pages or a shorter URL.
* No volatile fetch facts are signed: no `fetched_at_ms`, ETag, Last-Modified, raw source hash or
  HTTP status. Those live in bridge metadata (§6.1). This keeps an unchanged page set at the
  same version and avoids churning the mesh when only source headers change.
* `updated_ms` is the mirror's publication time (author-asserted, display-only, exactly as in
  v0.8). It is not source freshness.
* If the key is absent, the site is treated as authored for provenance purposes. If it is
  present but inconsistent, the manifest is rejected. A v0.9 bridge MUST NOT "repair" or ignore
  a malformed mirror map.

**Governance note.** ADR-0013's governance rule asks for a new manifest/format version when a
signing payload changes, with either an ADR amendment or a successor ADR. ADR-0019 is that
successor amendment: the key is optional and absent by default, a manifest without it is
byte-identical to v0.8, the signature domain and verification algorithm are unchanged, and v0.8
readers already tolerate unknown keys and hash the received body bytes. If the owner reads the
rule as requiring a manifest `v` bump for any new key, the fallback is a separate signed
provenance block (or manifest v2), which is a larger change; this is open decision §13 item 1.

### 5.2 What the signature proves, and what it does not

* It proves the **mirror operator** signed this exact page set, version and provenance.
* It proves the blocks hash to the manifest entries and the site key is the mirror key.
* It does **not** prove the source page said this, that the source is current, that the mirror
  had permission, or that the content is safe. "Checked" means "signed by this mirror key", not
  "the original is correct".

### 5.3 No impersonation rules

1. `body.site` is the mirror key, never the source domain, source brand or node id.
2. The source URL is attribution, not identity. It must not be rendered as an `om://` site key
   or as an official badge.
3. The UI MUST say "Mirrored copy" (or "Mirrored from <host>") and MUST NOT say "official",
   "authored by <source>" or use the source's logo/favicon. Images are dropped, so a logo cannot
   be rehosted as an image; source text may still contain a name, which is why the label is
   mandatory.
4. The mirror may keep the source page title (it is the page title), but the surface always
   carries the mirrored label.
5. If the source is itself an OMPage site, do not mirror it: cache/re-serve the original signed
   site so its own key remains the authority (v0.8 flows).
6. A mirror key rotation creates a new address; it never lets the new key claim the old site's
   version history.

### 5.4 Manifest example (diagnostic JSON projection, illustrative values)

```json
{
  "v": 1,
  "site": "<64-hex mirror site key>",
  "version": 3,
  "updated_ms": 1767225600000,
  "index": "index",
  "pages": [
    {"path": "index", "title": "Trail notes", "block": "<64-hex>", "size": 2140}
  ],
  "assets": [],
  "mirror": {
    "operator": "oslo-backbone",
    "sanitizer": "omp-mirror-html/1",
    "pages": [
      {"path": "index", "source_url": "https://example.org/trails/notes"}
    ]
  }
}
```

The wire form is canonical CBOR; this JSON is a diagnostic projection, not a wire object. The
block hash covers the exact CBOR page bytes, not this JSON.

### 5.5 Verification order

A receiver verifies a mirror manifest exactly like any v0.8 manifest, then applies the mirror
rules:

1. Envelope size ≤ 2 048 B; body is canonical CBOR; signature verifies with the address site
   key; `body.site` equals the address; `v == 1`; structure/limits valid ([pages.md §5.4](pages.md#54-tamper-version-and-downgrade-rules)).
2. If `mirror` is present: decode it, enforce the §5.1 rules, check one-to-one path coverage,
   check `source_url` syntax (https, no userinfo/query/fragment, ≤256 B), and check the encoded
   size. A failure rejects the manifest; do not cache or render it.
3. Verify every page block hash and size as usual. A block mismatch keeps the rest of the site
   and surfaces the page as unavailable.
4. Apply the normal version rules (rollback/equivocation/first contact). A mirror manifest is
   not special here.
5. Provenance is displayed from the signed map (plus the mandatory callout). If the signed map
   is absent, the site is "authored" and must not be labelled mirrored.

### 5.6 Mandatory provenance callout

Every mirrored page begins with:

```json
{"type":"callout","variant":"info","title":"Mirrored copy",
 "text":"This is a copy of example.org mirrored by oslo-backbone. It may be out of date and is not the original site."}
```

* Title ≤ 80, text ≤ 500; the operator label is truncated to fit.
* It is the first block, signed with the page.
* It is the fallback label for v0.8 / third-party readers that ignore the manifest `mirror` key.
* It does not replace the UI label; it is defence in depth.
* The truncation callout (§4.9), if present, is the last block.

---

## 6. Refresh, versioning, deltas and staleness

### 6.1 State and metadata

The bridge keeps a local mirror state record (metadata only; never page text):

| Field | Meaning |
| --- | --- |
| `mirror_site_key` | Public 64-hex mirror key |
| `version_counter` | Persistent last published mirror version (not derived from the cache) |
| `last_checked_ms` | Last completed refresh attempt |
| `last_success_ms` | Last successful fetch (200/304) |
| `last_error` | Stable error code, no body text |
| `consecutive_failures` | Backoff/stale counter |
| `source_sha256` | SHA-256 of the last fetched raw HTML (local audit; not signed) |
| `etag`, `last_modified` | Conditional-GET validators (local; never logged with values) |
| `source_gone` | Set on 404/410; the copy is kept and labelled |
| `published_version`, `published_body_hash` | Last mirror manifest actually stored |
| `published_envelope` | Exact last signed mirror `ManifestEnvelope` bytes (local; lets a cache clear republish the same version without re-signing a new one) |
| `next_check_ms` | Scheduler state |

### 6.2 Refresh algorithm

1. If disabled, entry disabled or not due, do nothing.
2. Conditional GET with stored validators (§3.3). `304`: update `last_checked_ms`,
   `last_success_ms`, clear the failure counter; **no version bump**.
3. `200`: sanitize. If the sanitized page bytes, title, paths and callout are identical to the
   published version, update the local source hash/validators and `last_checked_ms`; **no
   version bump**. A source that changes only dropped content does not churn the mesh.
4. If the signed page set changed (page bytes, title, path set, or the provenance map), build
   `version = version_counter + 1`, `updated_ms = now`, sign and publish. Persist the new counter
   with the page-store commit (or recover it from the stored version on restart); never publish
   a version lower than the persisted counter. Then GC stale blocks.
5. If publication fails (quota, signature, I/O), keep the previous version and counter; record
   the error; retry on the next schedule. Never publish a partial version.
6. `4xx`/`5xx`/timeout/TLS/parse failure: keep the previous version; increment
   `consecutive_failures`; back off; after 7 consecutive failures set `stale=true` and show
   "Source unavailable — showing the saved copy". Do not auto-delete. `404`/`410` sets
   `source_gone=true` immediately but still keeps the copy.

### 6.3 Persistent version counter (cache-clear safety)

The mirror version MUST NOT be derived only from the page store. If the operator clears the
page cache, the next publish would otherwise restart at v1, which peers that hold v5 would
reject as a rollback (and new peers would see an old-looking site). Therefore:

* `version_counter` lives in the mirror state, not in the page store; it is updated atomically
  with (or before) the page-store commit.
* `DELETE /api/pages/cache` clears page bytes/manifests but **not** the mirror state or counter.
  On the next run an unchanged mirror republishes the **same** signed manifest (same version and
  `updated_ms`) and re-fetches the blocks; it does not invent a new version for a local cache
  clear.
* If the counter is missing but a cached mirror site exists, recover `max(counter, cached.version)`.
* If both are lost and peers may hold old copies, the bridge MUST generate a new mirror key
  (new address) rather than publish v1 under the old key. The UI explains that this is a new
  site, not an update.
* Deleting the site and re-adding it with the same key keeps the counter; only an explicit
  `reset-key` creates a new address.

### 6.4 Version retention and GC

* `max_versions = 2`: keep the current manifest record and the previous manifest record
  (metadata/body bytes) for diagnostics and rollback evidence. Blocks from the previous version
  become stale and are evictable under the normal content-addressed GC; they are not kept
  forever.
* Stale blocks stay readable for the existing `UNREFERENCED_GRACE_MS = 60_000` grace
  ([`pages.rs`](../../crates/openmesh-bridge/src/pages.rs)) so an in-flight read of the old
  version does not fail.
* A block shared by another page/site is deleted only when no live manifest references it
  (content-addressed, not version-addressed) — the same rule as [pages-deltas.md §10](pages-deltas.md#10-stale-block-gc-semantics).
* If the new version would exceed the per-site or global quota, the publish fails closed; the
  previous version and counter remain; the activity log records `quota`.

### 6.5 Deltas

Mirror refreshes reuse the v0.9 delta contract, not a new format:

* The primary publish writes the full page blocks to the mirror's own store, so a first-contact
  reader can always fetch a complete manifest + blocks.
* When the mirror knows a receiver already has version N (for example a subscriber or a bridge
  it pushed to), it MAY send the `application/openmesh-page-delta+cbor` object from
  [pages-deltas.md](pages-deltas.md) carrying the new signed manifest + only changed page
  blocks. The embedded manifest is the same signed mirror manifest, including the `mirror` map.
* Never send a delta to a first-contact receiver; nothing about mirroring adds a delta request
  verb or a second signature domain.
* The v0.9 "typical update < 1 KiB" exit criterion is a **whole-delta** metric. A delta carries
  the signed manifest (567 B on the checked-in five-page fixture,
  [pages-deltas.md §9.3](pages-deltas.md#93-computed-sizes-on-the-fixture)) plus bindings, so a
  changed mirrored page larger than ≈311 B pushes the whole delta over 1 KiB (computed there).
  Mirroring does not change that metric; the UI must show the computed update cost rather than
  promise < 1 KiB for a 4 KiB article.

### 6.6 Staleness and source disappearance

* A mirror never claims freshness. `updated_ms` is the mirror publication time; the UI shows
  `last_success_ms` and "may be out of date".
* A source 404/410 is shown as "Source unavailable" while the saved copy remains readable.
* There is no automatic deletion after N failures; the operator decides. This avoids losing the
  only copy during a temporary outage and avoids a remote party causing deletion by returning
  410.
* If the source comes back, the copy updates normally (new version if the page set changed).

---

## 7. Cache, quotas, clear and takedown

### 7.1 Store placement

Mirrored sites use the existing page store, not a second store:

```
<data-dir>/pages/
  blocks/<sha256>.bin        # same content-addressed blocks; dedup across sites
  sites.redb                 # mirror site record (source: "mirror", mirror metadata)
<data-dir>/pages-mirror.json # config + state (0600)
<data-dir>/pages-mirror.key  # dedicated mirror key (0600, sealed per ADR-0014)
```

* The page store's `private=false`, `pinned=true` (default) and normal LRU/quota logic apply.
* Mirrored blocks are deduplicated against authored/cached sites by `SHA-256(bytes)`.
* The mirror site counts as one of the `pages.max_sites = 1 024` sites.

### 7.2 Quotas

| Quota | Value | Source / consequence |
| --- | --- | --- |
| Global page store | 64 MiB | v0.8 default, owner sign-off ([pages.md §8.3](pages.md#83-proposed-quota-defaults-chosen-not-measured)) |
| Per site | 1 MiB | v0.8 default; one mirror site with 4 × 4 KiB pages is ≈ 16 KiB, ≈ 1.6 % of the per-site quota (computed), plus manifest bytes |
| Max sites | 1 024 | v0.8 default; the mirror site is one |
| Pinned exemption | up to 25 % of global | v0.8 default; a pinned mirror counts here |
| Unreferenced grace | 60 s | existing `UNREFERENCED_GRACE_MS` |
| Source fetch cap | 256 KiB | proposed mirror cap (§3.4), unrelated to the 32 MiB attachment cap or the 256 KiB resource guard |

If the mirror is pinned and the pinned exemption is full, the refresh fails closed with an
actionable error ("unpin a site or raise the quota"); it MUST NOT evict another site to make
room. If the per-site quota is exceeded by a new version, the previous version stays.

### 7.3 Clear vs takedown

| Action | Effect | Does it remove the source config? | Does it reach peer copies? |
| --- | --- | --- | --- |
| `DELETE /api/pages/cache` (existing) | Clears page bytes/manifests, including mirror blocks | No | No |
| Disable mirror entry | Stops refresh, keeps the copy readable | No | No |
| Remove entry | New manifest version without that page; if it was `index`, a takedown stub or a new index is required | Yes (entry) | On next update, if peers fetch |
| Purge mirror site | Deletes the site record + blocks immediately | Yes | No |
| Confirmed factory reset | Clears page store; mirror config/key are reset with the bridge data | Yes | No |

A cache clear is **not** a takedown: if the config still has the entry, the next scheduled run
re-fetches it. Takedown means removing/disabling the entry (and purging if required).

### 7.4 Takedown semantics

* **Staged takedown (default courtesy):** publish one final mirror version whose `index` page is
  a signed `callout`/`paragraph` saying the mirror was removed, keep it for
  `takedown_grace_days` (30), then purge the site and blocks. This gives peers that refresh a
  chance to see the removal. It is not a guarantee.
* **Immediate purge:** `DELETE …/entries/{id}?purge=true` (proposed) removes the entry, site
  record and blocks now. Use it for a legal/copyright request where keeping the copy is not
  acceptable. Peers that already cached a copy keep it; there is no remote deletion protocol.
* **No remote takedown:** a source cannot call the bridge and delete a mirror. A bridge operator
  may act on a request manually; the activity log records the action (metadata only).
* **Factory reset:** the existing confirmed reset clears the page store; the mirror config/key
  are part of the reset data. A later re-enable must not resurrect an old address/version.

### 7.5 REST/CLI surface (implemented 2026-12-15)

Implemented in the bridge per ADR-0019 (off by default); the OpenAPI spec and WEBSOCKET-API rows
cover these routes. The shapes below are the contract the CLI/web/MCP surfaces use:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/pages/mirror` | Config (redacted) + mirror site key + state summary |
| PUT | `/api/pages/mirror` | Replace config (`confirm:true`); validates allowlist/entries/key |
| POST | `/api/pages/mirror/refresh` | Refresh one/all entries (`confirm:true`, rate-limited) |
| GET | `/api/pages/mirror/state` | Per-entry last check/version/error/source hash (metadata) |
| DELETE | `/api/pages/mirror/entries/{id}` | Disable/remove entry; `purge=true` for immediate purge |

Every write route must be added to `docs/api/openapi.json` and `scripts/check_openapi.py`. If a
WS event is added (`mirror_status`), it must be additive under
[WEBSOCKET-API §7](../architecture/WEBSOCKET-API.md#7-versioning); `page_site` may gain a
`mirror` metadata object, but no existing field changes meaning. No new event is required by
this contract.

---

## 8. Auditing, privacy and observability

### 8.1 Activity log entries

The existing activity log is a 256-entry metadata-only ring
([`activity.rs`](../../crates/openmesh-bridge/src/activity.rs)). Mirror actions append entries
with the existing shape (`source`, `method`, `path`, `summary`, `ok`, `error`); no page text,
fetched HTML, ETag value, cookie, header or body ever appears.

| Action | Example summary |
| --- | --- |
| Enable/disable | `mirror enabled for 4 entries` |
| Add/remove entry | `mirror entry trail-notes -> index (example.org)` |
| Scheduled/manual refresh | `mirror refresh v3: 1 changed, 3 unchanged, <bytes>, <duration>` |
| Refresh failure | `mirror refresh failed: timeout (entry trail-notes)` |
| Takedown/purge | `mirror entry removed; staged takedown v4` / `mirror site purged` |
| Key rotation | `mirror key rotated; new site key 3f9a…` |

Allowed metadata: mirror site key (public), entry id/path, source host/path (already public
provenance), version, bytes, duration, outcome, stable error code. Not allowed: page text,
source HTML, ETag/Last-Modified values, response headers, cookies, credentials, query strings
(which are rejected by policy).

### 8.2 Retention and privacy

* The activity ring is bounded; scheduled refreshes rotate old entries. It is an operator
  audit aid, not a compliance archive.
* Mirror state stores the raw source SHA-256 and validators locally; never publish them, never
  log validators with values.
* Fetching reveals the bridge IP and source URL to the source; that is inherent and is stated in
  the operator guide. Readers fetching a mirrored page reveal their interest to their bridge and
  radio observers, exactly as with any page.
* Mirrored sites are public by design; there is no private mirror mode. Do not mirror a source
  that requires credentials or private access.

### 8.3 Operational visibility

* `GET /api/pages/cache` continues to report bytes/sites/blocks/evictions; mirrored sites are
  included.
* The future `GET /api/pages/mirror/state` reports per-entry last check, next check, version,
  consecutive failures, source-gone/stale flags and byte counts; no page text.
* No Prometheus/telemetry endpoint is added by this contract. Counters may be exposed through the
  existing cache/state payloads.

---

## 9. UI labelling and states

### 9.1 Three labels, never mixed

| Label | Content | What the UI says |
| --- | --- | --- |
| **Authored** | A site published by this bridge or another author, not mirrored | "Published site" / "From site <short key>"; pinned if local author |
| **Mirrored** | A mirror manifest (signed `mirror` map) | "Mirrored copy" + source host + operator + "may be out of date" |
| **Example** | Demo mode / fixtures / seeded sample content | "Example" + a one-line "This is sample content for the demo" |

A page must never be labelled "Authored" because it has a valid signature from the mirror key;
the mirror map (or the local mirror registry, cross-checked with the signed map) decides. If the
signed map and local registry disagree, show "Provenance could not be verified" and do not claim
a source.

### 9.2 Beginner-facing copy

Follow [ux-help-system §6](ux-help-system.md): second person, active voice, no "simply"/"just",
jargon defined on first use, numbers with units and a comparison, no dead ends.

Examples:

* "Mirrored copy of example.org — saved 2 days ago. It may be out of date."
* "Checked copy: this bridge signed what it saved. It does not prove the original page is
  correct."
* "This copy was shortened to fit the radio. The original page has the full text."
* "Source unavailable. The saved copy still works; the bridge will try again later."
* "This is a demo page. It is not a real mirror."

The UI shows the source host and a copyable source address, not a clickable external link (v0.8
pages never navigate the browser; §7.2 of [pages.md](pages.md#72-in-app-only)). No source logo,
favicon or image is displayed (images are dropped by the sanitizer).

### 9.3 Advanced details

Advanced mode may show: full mirror site key, source URL, sanitizer profile, mirror version,
`updated_ms`, `last_success_ms`, block ids/sizes, bytes, computed frames/airtime, consecutive
failures, `source_gone`/`stale`, ETag present/absent (not the value), and the local source
SHA-256. It must not show page text in diagnostics/logs.

### 9.4 Airtime labels

Before a reader prefetches a mirrored page or a mirror site, show the computed airtime at the
current profile, with a comparison in the house style. A 4 KiB mirrored page at `MEDIUM_FAST` is
≈ 16.5 s (computed, 27 frames × 611 ms, §3.5); a 2 KiB page is ≈ 9.8 s
([pages.md §6.4](pages.md#64-airtime-computed-estimates-and-the-honest-restatement)). On
`LONG_SLOW`, say the copy is text-only and capped at 1 080 B. The mirror label does not change the
v0.8 "cached navigation = 0 airtime" rule.

### 9.5 v0.8 client fallback

A v0.8 reader ignores `mirror` but renders the mandatory first `callout` (§5.6), so it still sees
"Mirrored copy … not the original site". It will not show the source URL or operator label; that
is an accepted limitation, not a reason to omit the callout. A v0.8 bridge can cache/serve a
mirror manifest as an ordinary signed site (it verifies) but must not add mirror-specific labels.

### 9.6 Example content

Demo mode and checked-in fixtures are labelled "Example"; a demo mirror must use a reserved
`example.invalid`-style source and must never fetch. The UI must not present demo content as a
real mirrored page or as authored content.

---

## 10. Abuse and rate limits

### 10.1 Limits

| Limit | Value | Why |
| --- | --- | --- |
| Mirroring enabled | `false` default | No silent rehosting |
| Allowlist | Required, exact hosts | No arbitrary URL fetch |
| Mirror entries | ≤ 4 | Manifest/provenance cap; bounded crawl surface |
| Source bytes | 256 KiB encoded/decoded | Bounded parser memory; source load |
| Output bytes | 4 KiB default, ≤ profile cap | OMPage limits; honest airtime |
| Timeout | 20 s total | No hung fetch; bounded bridge resources |
| Redirects | ≤ 3, revalidated | Open-redirect/SSRF resistance |
| Concurrency | 1 per entry, 2 global | Bounded CPU/network |
| Refresh | ≥ 15 min, default 24 h, jitter ±10 % | Polite to sources; no refresh loop |
| Manual refresh | 1/entry/60 s, 10/hour global | No hammering via UI/API |
| Parser | ≤ 100 000 nodes, ≤ 64 depth | Bounded CPU/memory |
| Activity log | 256 entries | Existing ring; metadata only |
| Serving | v0.8 flow-C limits (1 req/s, 60/min per sender, 20 s timeout) | No new serving path |

### 10.2 Abuse cases and answers

* **SSRF / metadata service:** allowlist + resolve-and-reject private addresses + redirect
  revalidation + no proxy env.
* **DNS rebinding:** resolve immediately before connect, reject any non-global answer, connect
  only to checked addresses, revalidate on redirect.
* **Open redirect:** every hop must be HTTPS/443/allowlisted; a cross-host redirect outside the
  allowlist is rejected.
* **Decompression bomb:** `Accept-Encoding: identity`; a non-identity response is rejected, not
  decompressed.
* **Huge/slow response:** 256 KiB cap, 20 s deadline, stream abort, no retry storm.
* **Parser exhaustion:** node/depth caps; stop and emit a truncated page; no panic/abort.
* **Disk exhaustion:** one mirror site, 4 pages, 4 KiB default, per-site/global quotas, pinned
  exemption; fail closed.
* **Airtime exhaustion:** page/profile caps; explicit prefetch; UI estimates; no auto-fetch.
* **Copyright/takedown:** opt-in, attribution, no crawl, removal/purge, no public directory,
  operator responsibility documented.
* **Spam/abuse via mirrored content:** operator curation; no open submission; no auto-discovery.
* **Mirror as a proxy:** no pass-through, no arbitrary URL API, no response bytes served
  directly; only sanitized OMPage blocks are published.

### 10.3 Legal and source etiquette

* The operator must have the right to rehost the source. A mirror is not a licence.
* Do not crawl; one configured URL per page. Do not fetch `robots.txt` to discover more (there is
  no crawl); honour source terms and takedown requests as operator policy.
* Use the conditional GET validators and the 24 h default; identify the fetcher in the
  `User-Agent`; keep the optional contact current.
* Do not mirror a page that requires login, a cookie, a client certificate or a query token.
* If a source asks not to be mirrored, remove the entry and purge. There is no technical
  enforcement beyond the allowlist and the operator's action.

---

## 11. Implementation slices for the bridge/backbone owner

This document and ADR-0019 are contracts only. Nothing here is implemented by this change, and
no route/WS/OpenAPI edit is made. The bridge/backbone owner should land the following slices in
order, each with its own tests and docs:

| # | Slice | Deliverable | Gates / notes |
| --- | --- | --- | --- |
| 1 | Core manifest extension | Optional `MirrorMetadata` in `ManifestBody`, canonical order after `assets`, CDDL/size/coverage checks, verify with the existing domain, fixtures. | `cargo test -p openmesh-core`; no wire/vector change; existing manifests byte-identical. |
| 2 | Mirror state and key | `pages-mirror.json` load/save/validate; `<data-dir>/pages-mirror.key` generation/sealing; persistent version counter; no fetch yet. | 0600, ADR-0014 sealing, fail-closed without operator key; tests for validation/counter/cache-clear. |
| 3 | Fetch client | HTTPS-only, allowlist, DNS/private-address checks, redirect revalidation, no credentials/proxy, caps, deadline, conditional GET. | Hermetic local HTTPS test server; no public network in the default suite; SSRF/redirect/size/timeout tests. |
| 4 | Sanitizer `omp-mirror-html/1` | Bounded HTML tokenizer/tree, element mapping, text rules, links, tables, truncation, mandatory callout, determinism. | Fixtures `content/pages/fixtures/mirror-html/`; fuzz/negative corpus; dependency licence + NOTICE. |
| 5 | Mirror publisher | Build manifest with `mirror`; sign with mirror key; publish via page store; version counter; GC; quota failure; staged takedown. | Test v1/304/no-bump/bump/cache-clear/rollback/quota/takedown; reuse pages-deltas for updates. |
| 6 | Bridge API/CLI | Mirror routes (§7.5) + OpenAPI; CLI `pages mirror status/add/remove/refresh/purge`; activity entries; optional `pages_mirror` MCP tool (confirm-gated). | `check_openapi.py`; token/confirm; no secrets/page text; WS additive only if needed. |
| 7 | Web UI | Authored/Mirrored/Example labels, source host/operator, checked/stale/shortened/source-gone states, airtime estimate, copy-source action. | Web tests; no external navigation; fixtures render; accessibility/text labels. |
| 8 | Docs/help/operator guide | Help topic update, `docs/guides/pages.md` mirror section, operator runbook (allowlist, key, quotas, takedown). | `check_docs.py`, `check_help.py`; beginner copy rules. |
| 9 | Final gates | `cargo fmt/clippy/test`, web build/tests, docs/help/openapi checks, `git diff --exit-code -- protocol/vectors`, firmware host tests unchanged. | No vector regeneration, no firmware change. |

Do not start slice 1 until the owner confirms §13; in particular the optional manifest key and
the dedicated-key policy are compatibility surfaces.

---

## 12. Quantitative claims and their sources

| Claim | Source / status |
| --- | --- |
| Frame payload 240 B; 22-byte header | [PROTOCOL §4](../architecture/PROTOCOL.md#4-frame-format) |
| Resource chunks 180 B; ARQ/pacing unchanged | [PROTOCOL §9.2/§9.3](../architecture/PROTOCOL.md#92-chunks) |
| `MEDIUM_FAST` frame = 611 ms; `SHORT_FAST` = 194 ms; `LONG_SLOW` = 13 509 ms; 5 KiB image ≈ 17.8 s at `MEDIUM_FAST` | [PROTOCOL §9.4](../architecture/PROTOCOL.md#94-size-policy), [Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes) |
| `EU868` duty cap 10 % | [`util.rs:146-153`](../../crates/openmesh-core/src/util.rs) |
| Profile caps 24 / 12 / 6 KiB; `LONG_SLOW` effective 1 080 B | [`util.rs:262-286`](../../crates/openmesh-core/src/util.rs) (computed from the function) |
| 2 KiB ≈ 9.8 s; 8 KiB ≈ 30.6 s; 3.5 KiB first paint ≈ 13–17 s at `MEDIUM_FAST` | [pages.md §6.4](pages.md#64-airtime-computed-estimates-and-the-honest-restatement) (computed, conservative heuristic) |
| 4 KiB ≈ 16.5 s, 27 frames at `MEDIUM_FAST`; ≈2.6/≈5.2 s at `SHORT_TURBO`/`SHORT_FAST`; ≈55 s at `LONG_FAST`; ≈2 min 15 s at `LONG_SLOW` 1 080 B | **Computed here** with `frames = ceil(bytes/180)+4` and the profile full-frame times from PROTOCOL §9.4; upper bounds, not measurements |
| `MAX_RESOURCE_BYTES = 256 KiB` | [`engine.rs:139-141`](../../crates/openmesh-core/src/engine.rs) |
| Bridge attachment cap 32 MiB | [`attachments.rs:15`](../../crates/openmesh-bridge/src/attachments.rs) |
| OMPage limits: 64 blocks; headings ≤120; paragraph ≤1 000; list ≤20×200; code ≤2 000; table 2–4×1–16, cells ≤120; 8 pages; 16 assets; manifest hard ≤2 048 B | [pages.md §4.2/§5.2](pages.md#42-block-types-and-limits) |
| Page-store quotas 64 MiB / 1 MiB / 1 024 sites; pinned exemption 25 %; LRU | [pages.md §8.3](pages.md#83-proposed-quota-defaults-chosen-not-measured) (owner sign-off) |
| Unreferenced grace 60 s | [`pages.rs`](../../crates/openmesh-bridge/src/pages.rs) (`UNREFERENCED_GRACE_MS`) |
| Flow-C 1 request/s, 60/min per sender, 20 s client timeout | [pages.md §6.3](pages.md#63-distribution-and-fetch-flows) (owner sign-off) |
| Activity log 256 entries, metadata only | [`activity.rs`](../../crates/openmesh-bridge/src/activity.rs) (`ACTIVITY_CAPACITY`), [glossary](../glossary.md) |
| Checked-in five-page fixture manifest = 567 B; whole delta < 1 KiB only for a changed block ≤ ≈311 B | [pages-deltas.md §9.3](pages-deltas.md#93-computed-sizes-on-the-fixture) (measured fixture bytes/computed) |
| 4 × 4 KiB = 16 KiB ≈ 1.6 % of the 1 MiB per-site quota | **Computed here** (16 / 1 024 KiB); no manifest overhead included |
| 256 KiB source cap, 20 s timeout, 3 redirects, 4 pages, 4 KiB output, 15 min/24 h refresh, 2 versions, 60 s manual interval, 10 manual/hour, 30-day takedown grace, 7-failure stale threshold, 100 000 nodes/64 depth, 1 024-byte mirror map | **Proposed limits in this document**, not measurements; 256 KiB and 20 s follow the NomadNet page-proxy precedent ([research §6.1/§8.3](../research/nomadnet-bridge.md#61-fetch-flow)) and the flow-C timeout, but are mirror choices |
| Unknown manifest keys verify by body hash without re-encoding (v0.8 readers tolerate `mirror`) | [`pages.rs`](../../crates/openmesh-core/src/pages.rs) test `manifest_unknown_keys_are_tolerated_by_verifiers` |
| 32-byte key = 64 lowercase hex characters | Computed (4 bits/hex char), [pages.md §5.1](pages.md#51-site-key-format-full-32-byte-ed25519-public-key) |
| Public Mesh PSK is public; private-page cache default off | [pages.md §8.1](pages.md#81-placement-bridge-only-explicit-quota-bounded), [`public_channel.rs`](../../crates/openmesh-core/src/public_channel.rs) |

No field measurement is claimed anywhere in this document. Airtime figures are computed
estimates; proposed limits are product choices; fixture byte counts are checked-in bytes.

---

## 13. Owner decisions — confirmed 2026-12-15

All recommended answers below were confirmed by the owner on 2026-12-15 (delegated to the agent
team to choose what is best for users). Implementation follows them; the feature stays opt-in and
`enabled=false` until the external security review in item 8 is complete.

1. **Optional `mirror` manifest key.** Approve the additive v1 body key (recommended), or keep
   provenance only in the mandatory callout + bridge metadata. The key is the only way a v0.9
   client can verify attribution from the signed copy alone.
2. **Mirror defaults.** 4 pages, 4 KiB output, 256 KiB source, 20 s timeout, 3 redirects, 24 h
   refresh, 15 min floor, 2 versions (recommended). Smaller defaults are safer but less useful;
   larger ones need a fresh look at the manifest/profile caps.
3. **Dedicated mirror key.** Fail closed without an ADR-0014 operator key (recommended) versus
   allowing the legacy plaintext fallback for the mirror key. The node identity key must not be
   reused for the mirror site.
4. **Pinning.** Pin mirrored sites by default (recommended) or let LRU evict them like cached
   sites.
5. **Query strings.** Reject them (recommended) or allow them and accept that signed provenance
   publishes the query. Fragments remain rejected in config either way.
6. **Takedown courtesy.** Staged takedown version + 30-day grace (recommended), or immediate
   purge only. Immediate purge is always available for legal requests.
7. **Surface.** Which of REST, CLI and MCP ship first; whether `pages_mirror` is a confirm-gated
   write tool. Every REST route needs OpenAPI coverage in the same change.
8. **External review.** Whether the fetch client + sanitizer need an external security review
   before the feature leaves `enabled=false` (the v0.9 default stays off regardless).

---

## 14. Implementation note — bridge slice (2026-12-15)

This note records what landed for the bridge half of ADR-0019. It does not change §1–§13; where
the implementation needed a concrete choice inside the contract, the choice is stated here.

### 14.1 Files and dependency boundary

* `crates/openmesh-bridge/src/mirror/{mod,config,fetch,sanitize,state}.rs` — manager/scheduler/
  publisher, config validation, HTTPS fetch client, `omp-mirror-html/1` sanitizer and config/key/
  state persistence.
* `lib.rs` constructs the manager and passes it through `Shared`/`CoreRuntime`; `runtime.rs`
  drives [`MirrorManager::tick`] from the existing 1 Hz tick. `http/mod.rs` adds the §7.5 routes
  only.
* `crates/openmesh-bridge/src/pages.rs` gained two small additive methods:
  `publish_bundle_with_source` (the existing `publish_bundle` delegates with `"publish"`) so a
  mirror site record carries `source: "mirror"`, and `delete_site` for the confirmed immediate
  purge (content-addressed blocks shared with another site are kept). No page wire format, block
  type, limit or signing domain changed.
* `crates/openmesh-bridge/tests/mirror.rs` and
  `content/pages/fixtures/mirror-html/{text-article,dropped-active,tables,links,limits,
  text-safety,provenance}/` — checked-in HTML → expected canonical-CBOR fixtures. The fixture
  test only reads them; changing `expected.cbor` is a profile change.
* HTML parsing uses `html5ever` + `markup5ever_rcdom` (MIT/Apache-2.0), `unicode-normalization`
  (NFC), `encoding_rs` (declared charset) and `url`/`percent-encoding`. All are recorded in
  `NOTICE`; `cargo audit` is unchanged apart from the new permissive crates.

### 14.2 Config and state format

`<data-dir>/pages-mirror.json` (0600) holds the §2.1 config object at the top level and a
`state` object alongside it, matching §7.1's "config + state" line:

```json
{ "version": 1, "enabled": false, "operator": "…", "contact": "", "allow_hosts": [],
  "entries": [], "limits": { "…": "…" },
  "state": { "state_version": 1, "mirror_site_key": null, "version_counter": 0,
             "published": null, "previous": null, "entries": {}, "takedown": null,
             "manual_refresh_history_ms": [] } }
```

`published`/`previous` retain at most `limits.max_versions` (≤ 2) signed manifest records as
`{version, updated_ms, body_hash, body_hex, envelope_hex, page_count, page_bytes, stored_ms}`;
`envelope_hex` is the exact signed envelope, so a cache clear republishes the same version and
`updated_ms` without re-signing. The `state` object never contains page text or source HTML.
`version_counter` is persisted here, not in the page store, and survives `DELETE /api/pages/cache`.
A malformed config/state is rejected as a whole; at startup the manager stays disabled with a
`load_error` until a valid `PUT` replaces it. A state file whose counter is missing is recovered
from a cached mirror site's version at load.

The dedicated key is `<data-dir>/pages-mirror.key` (0600, atomic write). It uses the ADR-0014
XChaCha20-Poly1305 construction with the operator key file (`OPENMESH_IDENTITY_KEY_FILE`): HKDF-
SHA256, 16-byte salt, 24-byte nonce, header as AAD, 32-byte seed + 16-byte tag. The magic is
`OMMIRROR` and the KDF info is `openmesh/v1/mirror-kek` (domain-separated from the identity seed
envelope); the public key is a normal Ed25519 site key and only that 64-hex value is exposed.
Creation without an operator key fails closed (`operator_key_required`); an unsealed/plaintext or
wrong-key file is rejected. There is no key-rotation route in §7.5; rotating means replacing the
file and re-adding entries, which yields a new `om://` address as §2.4 requires.

### 14.3 REST shapes and statuses

The exact operations are in `docs/api/openapi.json` and the WEBSOCKET-API §5.4 summary. Additive
convenience fields exist for the CLI/web clients: `GET /api/pages/mirror` also returns top-level
`enabled`, `mirror_site_key`, `version_counter` and `operator`; `PUT` accepts either
`{"confirm":true,"config":{…}}` or the config fields at the top level with `confirm`; `POST
refresh` accepts `id` or the `entry` alias and returns `{ok, manual, queued, changed, unchanged,
failed, results[]}`; `DELETE …?purge=true&confirm=true` returns `{ok, id, removed, purge,
takedown: true|false, takedown_state?, site_purged?}`. Statuses: `400` confirmation/invalid
config, `401` unauthenticated, `404` unknown entry, `409` disabled/key-required/index conflict/
busy, `413` body over 64 KiB, `429` manual-refresh limit with `Retry-After`.

### 14.4 Fetch, scheduler and versioning choices inside the contract

* The fetch trait is per-hop and redirects are handled by the caller, so every hop is revalidated
  (scheme/port/userinfo/query/fragment/allowlist/path) and resolved; the real client rejects if
  **any** DNS answer is non-global, pins `resolve_to_addrs` to the checked addresses and does not
  expose the connected peer address (the contract's "where the client exposes it" case).
  `HTTP(S)_PROXY` is ignored with `no_proxy`; no cookies/auth/Referer/client certificate.
* A refresh run batches all entries fetched in that run into **one** publish, and a publish fills
  in any enabled configured entry that has no page yet, so a first enable or a new entry cannot
  create a partial version followed immediately by another bump.
* A 304 updates check/success times and validators without a version bump. A 200 whose sanitized
  page set is byte-identical to the retained body (titles, paths, provenance included) also does
  not bump. Dropped-content-only changes therefore do not churn the mesh.
* After `DELETE /api/pages/cache`, the retained envelope is republished at the same version and
  `updated_ms` with deterministically re-sanitized blocks. Because §2.3 forbids fetching a
  disabled entry, a recovery publish omits a disabled entry whose blocks are gone and bumps the
  version; enabled entries are refetched. The counter itself is never reset.
* Takedown removes the entry from the config, publishes one courtesy version (a tombstone at
  `index` when the last entry is removed) and stores `takedown {since_ms, purge_after_ms,
  source_url, version}`. The runtime tick purges when due. `?purge=true` deletes the site record
  and unreferenced blocks immediately. A source 404/410 only sets `source_gone`; it never deletes.
* `PageStore::publish_bundle_with_source` records `source: "mirror"`; the `page_site` event is the
  only WS emission (no new event type). The signed `mirror` map remains the authoritative
  provenance; the first page block is always the "Mirrored copy" callout.
* The sanitizer parses with html5ever (scripting disabled) and enforces the 100 000-node/64-depth
  caps during its own traversal because the source body is already capped at 256 KiB. It maps
  the §4.2 allowlist, drops §4.3 subtrees, rewrites same-site links to configured page paths,
  emits external links as inert text, flattens nested lists, treats the first all-`th` table row
  as column names (otherwise empty column names), and appends the explicit "Shortened copy"
  callout when the output cap or a block limit shortens the page.
