# OpenWeb pages: author, publish and operate sites

Operator and author guide for the **OMPage v1 page stack** (released in v0.9.0 and carried through
v1.0.x), plus the flow-C, message-link and mirroring surfaces in v1.1.0 for v1.1.0.
It covers the OMPage v1 authoring format, the `openmesh-cli pages` commands, the airtime and size
budget, the bridge page store and its quotas, explicit flow-C pulls, private-page policy and the
known gaps. OMP/1 is unchanged: pages ride the existing attachment resource path, and
`protocol/vectors/` is untouched.

**Normative contracts**

* [OMPage v1 design](../design/pages.md) — blocks, canonical CBOR, manifest, address grammar.
* [ADR-0013](../adr/0013-openweb-pages.md) — decisions and deferrals.
* [Catalog/announce contract](../design/pages-catalog.md) — hint documents and discovery rules.
* [Deltas contract](../design/pages-deltas.md) — block-level update documents.
* [Page fixtures and schema](../../content/pages/README.md) — `content/pages/ompage-v1.schema.json`
  and the five-page `text-site` fixture.
* [REST contract](../api/openapi.json) — `/api/pages/*`.
* [WebSocket contract](../architecture/WEBSOCKET-API.md#52-openweb-page-bundles-v08) —
  `page_site`, `page_fetch_progress`, `page_cache`.
* [PROTOCOL Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes) — frame and resource
  airtime anchors.
* Beginner help topic: [Pages and sites](../../content/help/pages.md).

> **Scope in one sentence.** A site is a signed, content-addressed set of small declarative pages;
> the client owns presentation, the bridge owns the durable cache, and a page costs radio time only
> when it actually has to cross the mesh. There is no remote code, no stylesheet and no automatic
> fetching.

---

## 1. What the page stack includes — and what it does not

**Shipped in v1.1.0 (carried from v0.9.0):**

* OMPage v1 types, strict limits, canonical CBOR, SHA-256 block ids and Ed25519-signed manifests in
  `openmesh-core`, replayed by the checked-in golden page fixtures.
* A bridge page store with verification before write, content-addressed deduplication, quotas,
  LRU eviction, session-private sites and REST reads.
* `POST /api/pages/publish`; `GET /api/pages/sites`, `/api/pages/sites/:key` and
  `/api/pages/sites/:key/page`; `GET`/`DELETE /api/pages/cache`; the authoring helpers
  `GET /api/pages/authoring-key` and `POST /api/pages/sign`.
* Explicit flow C through `?fetch=1&peer=<node-id>`, with a 20 s timeout and per-sender rate limits.
* Block-level page deltas and version manifests over the existing resource path (embedded signed
  target manifest, only changed page blocks carried, fail-closed on base/replay/rollback/tamper).
* Image tiers inside bundles: manifest `assets`, content-addressed image files, and a bridge
  `/api/pages/sites/:key/block/:id` read route served only for manifest-referenced blocks.
* A public-mesh site catalog: bridge hint store + `GET/POST/DELETE /api/pages/catalog` and the
  `page_catalog` event; CLI catalog verbs; a web Discover tab with unverified-hint labelling.
* The opt-in repeater/room-server page cache (public-channel only, quotas/LRU, flow-C serving).
* Android renderer parity: the same golden fixtures render, and manifest/version/block hashes are
  verified through the Rust core over UniFFI.
* CLI `pages validate|pack|publish|browse|sites|cache|serve|catalog`.
* `pages serve` — a loopback-only authoring preview server (escaped static HTML, no remote content).
* Web Pages screen: `om://` address bar, Discover/Sites tabs, device cache, provenance labels, the
  bundled demo example and a native OMPage renderer with explicit image loading.
* Playwright end-to-end coverage of the demo, chat, Pages, help and mobile flows.
* MCP read tools `openmesh_pages_get` and `openmesh_pages_cache`, and confirm-gated write tool
  `openmesh_pages_publish` (32 MCP tools in v1.1.0; see [the MCP reference](../agents/mcp.md)
  for the current table).

**New in v1.1.0:**

* Web **Fetch over radio** for an uncached site/page, with a known-peer selector and
  `page_fetch_progress` handling; it starts only when the user presses the button.
* CLI `pages fetch <om://...> --peer <node-id>`, which sends the explicit flow-C request through
  the bridge, polls for the verified result and renders it; `pages browse` error copy points at it.
* Web message links: a valid `om://` address in a direct or channel message renders as an explicit
  **Open in Pages** button with the existing confirmation modal; no auto-fetch.
* Android mesh page pipeline: `om://` address bar; on-device cache (64 MiB global / 1 MiB per
  site / 1,024 sites, LRU, private/session only); explicit flow-C fetch (manifest then one block,
  20 s timeout, 1 req/s and 60/min pacing, peer among engine-known nodes); Rust-core verification
  of manifest/block/page; mirror provenance from the signed manifest; Public Mesh catalog hints
  with **UNVERIFIED HINT** + explicit **Open**; cache/catalog clear and typed failures.
* OpenWeb mirroring (accepted ADR-0019): CLI `pages mirror status|add|remove|refresh` and bridge
  REST routes, off by default (`enabled=false`), one mirror site with up to four labelled,
  text-only pages signed by a dedicated mirror key.
* MCP `openmesh_pages_catalog` (read-only unverified hints), `openmesh_pages_mirror` (read-only)
  and confirm-gated `openmesh_pages_mirror_refresh`; the server now has 33 tools.

**Not yet — do not promise these:**

| Gap | Current state |
| --- | --- |
| Opening an `om://` link from an Android or CLI message | The **web** client renders explicit open-in-Pages buttons with a confirmation modal; Android and CLI still copy/paste the address. |
| Android bridge REST client | Not yet: no bridge-connected catalog, mirror status or settings. The app uses its own engine and Public Mesh catalog hints. |
| Android image-tier page fetch/render | Not yet; image blocks still show placeholders. The asset cache API exists. |
| Android passive page-block ingest and page serving | Not yet: only explicit flow-C fetch plus catalog hints; the device does not serve cached pages to peers. |
| Android peer discovery beyond engine-known nodes | Not yet; fetch peers come from nodes the engine already knows. |
| Android page device/instrumentation QA | Not yet; page tests are JVM unit tests. |
| Page deltas for image/asset changes | v0.9 deltas are page-level only; publish the full site when assets change. |
| OpenWeb mirroring activation review | Implemented in v1.1.0, opt-in and off by default; **shipped in v1.1.0** and needs the external security review before activation. See the [mirroring contract](../design/pages-mirroring.md) and [ADR-0019](../adr/0019-openweb-mirroring.md). |
| Forms, actions, feeds, signed WASM apps | v1.3, with their own ADRs. |

---

## 2. Authoring format

### 2.1 A page

A page is one JSON object with a format version and a flat block list. The packer emits canonical
CBOR; JSON is for authoring and review.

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

The v1 block set is `heading`, `paragraph`, `list`, `quote`, `code`, `table`, `image`, `link`,
`divider` and `callout`. The normative field-by-field limits are in
[pages.md §4](../design/pages.md#42-block-types-and-limits); the JSON Schema is
[`content/pages/ompage-v1.schema.json`](../../content/pages/ompage-v1.schema.json). In particular:

* a page has at most **64 blocks**; the page target is **≤ 2 KiB**, and the hard cap is the target
  profile's attachment limit;
* link targets are **same-site paths** or `om://` addresses only — `http(s)`, `data:`, `blob:`,
  `javascript:`, iframes, SVG and any executable content are pack errors;
* unknown block types are skipped and counted by readers, while an unknown **format version** is
  refused (no partial render);
* there are no styles, scripts, forms or remote fetches, and no automatic link detection: an
  `https://…` string in a paragraph is plain text.

### 2.2 A site directory

`pages pack` reads a descriptor named `site.json` and the page files it lists. The checked-in
fixture is the reference:

```text
content/pages/fixtures/text-site/
  site.json                 # version, updated_ms, index, pages[]
  pages/index.json          # authoring JSON, one file per page
  pages/about.json
  blocks/index.cbor         # generated/checked-in transported bytes
  manifest-body.cbor
  manifest-envelope.cbor
  expected.json
```

The descriptor fields are `version` (monotonic per site key), `updated_ms` (author's claim, display
only), `index` (root page path), `pages[]` (`path`, `title`, `file`), an optional `channel` hint and
an optional `assets[]` list for v0.9 image tiers. A `test_key` block is accepted for deterministic
offline tests only; its warning must contain `TEST`, and a production seed must never be used this
way.

### 2.3 Images (v0.9)

An `image` block references a content-addressed block. The author lists that block, its MIME and
the site-relative file in `site.json`:

```json
{
  "assets": [
    {
      "block": "<SHA-256 of images/ridge.png>",
      "mime": "image/png",
      "file": "images/ridge.png"
    }
  ]
}
```

Supported image MIMEs are `image/png`, `image/jpeg`, `image/webp` and `image/avif`; SVG and other
types are refused. `block` must be the SHA-256 of the file bytes (for example
`sha256sum images/ridge.png`). The packer computes the signed `size` from the file, checks the
hash, MIME and profile cap, and carries the exact bytes in the `.ompb` blocks map. The
`image-site` fixture under `content/pages/fixtures/` is the checked-in example (a deterministic
2×2 PNG, 86 B). Readers load an image only after an explicit tap, through
`GET /api/pages/sites/:key/block/:id`; the page remains readable when the image is absent. Page
deltas stay page-level and refuse an asset-list change (`pages pack --delta-from` says so); publish
the full site when images change.

> **Signing.** For a real site, omit `test_key`. `pages pack` then calls the bridge at
> `--api`/`--token` for its authoring site key and a detached signature over the canonical manifest
> body. The bridge signs with its node identity; the seed never leaves the bridge, and the CLI
> never reads identity files. If the bridge is unreachable, the command fails; it never falls back
> to an offline production key. The fixture's public key is
> `9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220` and must never sign a real
> site.

### 2.4 Addresses

`om://<site-key>` normalises to the manifest index; `om://<site-key>/<page>` opens one page. The
site key is the full Ed25519 public key: 64 lowercase hex characters. A page path is 1–64 bytes of
`/`-separated segments, each 1–32 characters from `[a-z0-9._-]`, may not start with `.`, and must
not contain empty segments, `..`, percent-encoding, `?` or `#`. The maximum address length is 135
characters. Short site keys (first 8 hex + `…`) are display-only.

---

## 3. Commands

All flags below were checked against the working-tree CLI (`openmesh-cli pages <cmd> --help`).
Global options (`--api`, `--ws`, `--token`, `--token-file`, `--sim`, `--json`) go **before** the
`pages` subcommand. The defaults are a bridge at `http://127.0.0.1:8787` and its token file.

### 3.1 `pages validate`

```text
openmesh-cli pages validate <PATH> [--profile <PROFILE>] [--region <REGION>]
```

Offline: no bridge or network. `PATH` may be a page `.json`/`.cbor`, a packed `.ompb`, or a site
directory. A directory is checked as authoring source (`site.json`) and, when present, as a packed
site (`manifest-envelope.cbor` + `blocks/*.cbor`), including the signature. `--profile` also
enforces the transport cap (default region `EU868`).

```sh
openmesh-cli pages validate content/pages/fixtures/text-site
openmesh-cli pages validate content/pages/fixtures/text-site/blocks/index.cbor --profile MEDIUM_FAST
```

### 3.2 `pages pack`

```text
openmesh-cli pages pack <SITE_DIR> --out <PATH> [--profile <PROFILE>] [--region <REGION>]
```

The output is a deterministic local `.ompb` container (canonical CBOR, manifest envelope and each
referenced block). It is a local/export format, **not** an on-air object. Defaults: `MEDIUM_FAST`
and `EU868`. Every block must fit the effective cap for that profile/region, and the manifest
envelope must fit its hard limit; both are pack errors, never silent truncation.

```sh
# Fixture path: TEST-ONLY key, fully offline.
openmesh-cli pages pack content/pages/fixtures/text-site \
  --out /tmp/text-site.ompb --profile MEDIUM_FAST --region EU868

# Production path: the running bridge holds the authoring identity.
openmesh-cli --api http://127.0.0.1:8787 \
  pages pack ./my-site --out ./my-site.ompb --profile MEDIUM_FAST --region EU868
```

### 3.3 `pages publish`

```text
openmesh-cli pages publish <BUNDLE> [--yes]
```

Uploads the bundle to `POST /api/pages/publish` with the bearer token. It re-validates the bundle,
then asks for confirmation; `--yes` is required when stdin is not a terminal. HTTP errors are
translated into actionable messages, and the token is redacted.

```sh
openmesh-cli pages publish /tmp/text-site.ompb --yes
```

The CLI sends `"public": true, "pinned": true`: a CLI-published site is public, persisted, eligible
for flow-C serving and pinned against LRU eviction (up to 25 % of the global quota). To publish a
**private** site, use the REST API (or the MCP publish tool) with `"public": false`. Private sites
are session-only by default and are never served to peers.

### 3.4 `pages browse`

```text
openmesh-cli pages browse <ADDRESS>
```

Resolves an `om://` address through the bridge and renders the cached page as text (80 columns),
with a provenance line. It reads only cached pages: if the bridge does not have the site or page,
it says so and points at `openmesh-cli pages fetch <address> --peer <node-id>`.

```sh
openmesh-cli pages browse om://9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220
```

### 3.5 `pages fetch`

```text
openmesh-cli pages fetch <ADDRESS> --peer <NODE_ID>
```

Sends an explicit flow-C request (`?fetch=1&peer=<node-id>`) through the bridge and waits (up to
25 seconds) while polling plain GETs for the verified manifest and page, then renders the page. A
bare `om://<site-key>` fetches the manifest first and then its index page. The peer must be a
known node (announce or contact). The command does not write page bytes itself; the bridge caches
the verified result. Nothing is fetched automatically and links are not followed.

```sh
openmesh-cli pages fetch om://<site-key>/index --peer <node-id>
```

The web reader exposes the same pull as **Fetch over radio** (choose a known peer, press the
button; progress comes from `page_fetch_progress`). The Android client performs its own explicit
flow-C fetch through its engine when you open an uncached `om://` address; it does not need the
bridge REST API.

### 3.6 `pages sites` and `pages cache`

```text
openmesh-cli pages sites
openmesh-cli pages cache
openmesh-cli pages cache clear [--yes]
```

`sites` lists the bridge's cached sites (key, version, page count, bytes, update time). `cache`
prints the page-store accounting; `cache clear --yes` deletes every cached page and manifest plus
the session-private area (the REST equivalent is `DELETE /api/pages/cache` with
`{"confirm": true}`). Clearing never touches messages, contacts or identity.

### 3.7 `pages serve` — local authoring preview

```bash
openmesh-cli pages serve <site-dir> [--port <PORT>] [--profile <PROFILE>] [--region <REGION>]
```

Starts a loopback-only preview (`127.0.0.1:<PORT>`, default 4321; `0` picks an ephemeral port) that
packs the site locally — no bridge, no signing, no identity seed — and serves `/<page>` as escaped
static HTML plus `/<page>.json`, `/site.json` and `/manifest.json` for tooling. Links stay same-site;
`om://` targets render as text; image blocks show alt/caption placeholders; the response CSP is
`default-src 'none'` with no remote references. `--profile/--region` still enforce the attachment
cap. See `docs/design/pages.md` §10 for the contract row.

### 3.8 `pages catalog` — discovery hints

```bash
openmesh-cli pages catalog list [--fresh] [--json]
openmesh-cli pages catalog export --out <catalog.cbor>
openmesh-cli pages catalog import <catalog.cbor> [--yes]
openmesh-cli pages catalog announce <catalog.cbor> [--yes]
openmesh-cli pages catalog clear [--yes]
openmesh-cli pages validate <bundle-or-site> --catalog <catalog.cbor>
```

Catalog documents are **canonical-CBOR hint lists** announced on the Public Mesh; they are unsigned
and never authority — the signed site manifest is the only provenance. `list` reads the bridge
catalog (`GET /api/pages/catalog`); `export` rebuilds one canonical document from the fresh hints
and refuses to overwrite; `import`/`announce` validate with the core limits and post to
`/api/pages/catalog/announce` after an explicit confirm; `clear` deletes hints only (sites, pages
and cache are untouched); `validate --catalog` cross-checks a bundle against a hint and reports
stale/expired/version mismatches as warnings.

### 3.9 `pages mirror` — opt-in URL mirroring

On `main` for v1.1.0, `pages mirror` inspects and configures the operator mirror
policy:

```text
openmesh-cli pages mirror status [--json]
openmesh-cli pages mirror add --id <ID> --source-url <URL> [--path <page>]
  [--allow-host <HOST>] [--refresh-s <SECS>] [--operator <LABEL>]
  [--disabled] [--enable] [--yes]
openmesh-cli pages mirror remove <ID> [--purge] [--yes]
openmesh-cli pages mirror refresh [ID] [--yes]
```

`add` replaces the bridge mirror config with the same policy plus one entry (the exact source host
must already be allowlisted or be passed with `--allow-host`); nothing is fetched until mirroring
is enabled. `refresh` asks the bridge for a manual refresh (one per entry per minute and ten per
rolling hour by default; over budget returns 429). `remove --purge` asks for immediate removal
instead of a staged takedown courtesy version. Mirroring is **off by default**, is **not in
v1.1.0**, and needs the external security review before activation. The operator walkthrough is
in the [user guide §8](user-guide.md#8-openweb-pages-and-catalog); contracts are
[ADR-0019](../adr/0019-openweb-mirroring.md) and the [mirroring design](../design/pages-mirroring.md).

---

## 4. Size and airtime

### 4.1 Transport anchors

OMP/1 frame payload is **240 bytes**; chunks are **180 bytes**. At `MEDIUM_FAST` a full frame is
**611 ms** of channel time, a small ACK is about **335 ms**, and a 100-character text message is
**519 ms** ([PROTOCOL Appendix A](../architecture/PROTOCOL.md#appendix-a--worked-sizes)). A 5 KiB
resource is 34 frames and about **17.8 s**. Pages reuse that resource path and ARQ unchanged.

### 4.2 Profile caps

`util::max_attachment_bytes` takes the smaller of the profile's default attachment cap and a 90 s
airtime budget, then clamps to one hour at the region's duty cycle. For `EU868` (10 % duty):

| Profile | 240 B frame | Default cap | Effective `max_attachment_bytes` |
| --- | --- | --- | --- |
| `SHORT_TURBO` / `SHORT_FAST` | 97 ms / 194 ms | 24 KiB | 24 KiB |
| `MEDIUM_FAST` | 611 ms | 12 KiB | 12 KiB |
| `LONG_FAST` | 2 034 ms | 6 KiB | 6 KiB |
| `LONG_SLOW` | 13 509 ms | 1 536 B | **1 080 B** (90 s budget clamps the default) |

`pages pack --profile` enforces the effective cap per block. On `LONG_SLOW` the 2 KiB index target
is unreachable: keep the site text-only and shorter, or pack for a faster profile. Every node that
reads the site must use the same radio profile.

### 4.3 Computed estimates

These are **computed estimates**, not measurements, produced with `openmesh-cli airtime` (the
repository calculator: `frames = ceil(bytes / 180) + 4`, one manifest plus about three ACKs per
resource, each counted at the full 611 ms frame). Real transfers are slightly cheaper when ACKs are
small and more expensive with retries. Wall clock assumes the `EU868` 10 % duty cap and no
contention.

| Payload | Frames | Channel airtime | Wall clock at 10 % duty |
| --- | --- | --- | --- |
| 800 B delta | 9 | 5.5 s | ≈ 55 s |
| 1 KiB manifest | 10 | 6.1 s | ≈ 1 min 01 s |
| 2 KiB index | 16 | 9.8 s | ≈ 1 min 37 s |
| 3.5 KiB first paint (manifest + index) | 24 | 14.7 s | ≈ 2 min 26 s |
| 5.4 KiB fixture bundle | 35 | 21.4 s | ≈ 3 min 33 s |
| 8 KiB site | 50 | 30.6 s | ≈ 5 min 05 s |
| 16 KiB site | 96 | 58.7 s | ≈ 9 min 46 s |

The product target is **index ≤ 2 KiB; first paint ≤ 3.5 KiB and ≤ 15 s channel airtime at
`MEDIUM_FAST`**. The 8–16 KiB bundle is a site-size target for a cached/background fetch, not a
first-load promise. Per-block resources add a manifest and ACKs per page; a rough computed example
is an 8 KiB site as five blocks ≈ 40.3 s versus 30.6 s as one blob (about +30 %). That overhead buys
page-granular caching and instant navigation.

Cached reads cost **0 airtime**. Nothing prefetches automatically: opening a page is the only
trigger, and there is no crawl.

To recompute for a payload/profile:

```sh
openmesh-cli airtime --bytes 3584 --profile MEDIUM_FAST --region EU868
```

---

## 5. Bridge page store and configuration

### 5.1 Defaults

| Setting | API key | Default | Effect |
| --- | --- | --- | --- |
| Global quota | `pages.max_bytes` | 64 MiB | Payload budget for the whole store |
| Per-site quota | `pages.per_site_bytes` | 1 MiB | Protects the cache from one large/hostile site |
| Max sites | `pages.max_sites` | 1 024 | Bounds site metadata |
| Eviction | — | LRU by `last_used_ms` | Live blocks only; pinned/author sites exempt up to 25 % of the global quota |
| Private cache | `pages.cache_private` | `false` | Private sites are session-only |

These are chosen product defaults, not measurements. They are exposed and changed through the
authenticated config API; `RuntimeConfig` is persisted in the bridge `meta` table, so values
survive a restart:

```sh
TOKEN=$(cat ~/.config/openmesh/bridge-token)
curl -fsS -X PATCH http://127.0.0.1:8787/api/config \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"pages":{"max_bytes":134217728,"per_site_bytes":1048576,"max_sites":1024,"cache_private":false}}'
```

`PATCH` and `POST` are accepted for the config write. There is no separate TOML file for these
keys; use the authenticated config API (the CLI `config` command only shows config and manages the
regulatory override).

### 5.2 REST surface

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/pages/authoring-key` | Bridge Ed25519 public authoring key (`site_key`, `algorithm`) |
| POST | `/api/pages/sign` | Sign one canonical manifest body; `confirm:true`; returns `site_key`, `signature`, `envelope` |
| POST | `/api/pages/publish` | Publish envelope + blocks; `confirm:true`; verifies before write |
| GET | `/api/pages/sites` | Cached sites (durable + session-private), newest LRU first |
| GET | `/api/pages/sites/:key` | Site metadata, page list, MIME and reader diagnostics |
| GET | `/api/pages/sites/:key/page?path=<page>` | Exact page bytes with its page MIME; omit `path` for the index |
| GET | `/api/pages/cache` | Bytes, sites, blocks, quotas, evictions, private session accounting |
| DELETE | `/api/pages/cache` | Clear with `{"confirm":true}` or `?confirm=true` |

The publish body is JSON:
`{"confirm":true,"manifest":"<base64 envelope>","blocks":{"<64-hex block id>":"<base64 bytes>"},"public":true,"pinned":true}`.
Every referenced block is required; extra unreferenced blocks are ignored. Block ids and the
manifest signature are verified before anything is written. A rollback or same-version
equivocation is rejected without overwriting the cached copy. Sizes over the per-site or global
quota return `413`; a malformed or tampered bundle returns `400`. A version conflict returns `409`.

`GET /api/pages/cache` is metadata only and is safe to expose to the advanced panel; page text is
never included in events or cache reports. WebSocket clients receive `page_site`,
`page_fetch_progress` and `page_cache` events; see
[WEBSOCKET-API §5.2](../architecture/WEBSOCKET-API.md#52-openweb-page-bundles-v08).

Mirroring adds `GET`/`PUT /api/pages/mirror`, `POST /api/pages/mirror/refresh`,
`GET /api/pages/mirror/state` and `DELETE /api/pages/mirror/entries/:id` in v1.1.0; these are not
in the v1.1.0 tag. They are confirm-gated writes and return metadata only (no page text or source
bodies).

### 5.3 Clearing and factory reset

* `openmesh-cli pages cache clear --yes`
* `curl -X DELETE -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
    -d '{"confirm":true}' http://127.0.0.1:8787/api/pages/cache`
* A confirmed `POST /api/admin/reset` also clears the page store.

Clearing removes page data only. It does not remove messages, contacts, channels or identity.
Private session data is always cleared, regardless of `pages.cache_private`.

---

## 6. Flow C: explicit pulls, privacy and rate limits

Flow C is how a bridge fetches an uncached **public** site from a known peer:

```text
GET /api/pages/sites/<key>?fetch=1&peer=<node-id>
GET /api/pages/sites/<key>/page?path=<page>&fetch=1&peer=<node-id>
```

The answer is `202` with a `page_fetch` payload (`requested`, `kind`, `block`, `path`, `peer`) and
progress arrives as `page_fetch_progress` events. It is always explicit: no crawl, no prefetch, no
following links, no background fetch.

* **Requests** are ordinary direct `control` app messages:
  `OM/page/1 root <64-hex site key>` or `OM/page/1 block <64-hex block id>`. They are hidden from
  chat and never shown as bubbles.
* **Server rules:** answer only for public sites it has, from cache only; never proxy or crawl for
  a third party. At most **1 request/s per sender** and **60 requests/min per sender**. A miss is
  silent.
* **Client rules:** one outstanding request per site, **20 s** timeout, and a no-answer state that
  says the site may still be available on another node. Page text is never logged.
* **Privacy:** private sites are never served (`serveable_manifest`/`serveable_block` refuse them),
  and flow-C metadata is visible to the participating peers by design. The site key is
  self-authenticating, so a wrong peer is a denial, not a forgery.

The v1.1.0 web reader does not send `fetch=1`, and `pages browse` has no fetch flag. On `main`
for v1.1.0, the web reader's **Fetch over radio** action, `pages fetch` and the Android client
start the same explicit pull; the MCP `openmesh_pages_get` tool still only reads cached pages,
and `openmesh_pages_catalog` returns unverified hints. None of them auto-fetches, and a message
`om://` link only opens Pages after confirmation. You can still use the REST routes above
directly when you intentionally want to pull from a known peer.

---

## 7. Private pages

A page can be public, private or session-private:

* **Public** — published with `public:true` (the CLI default). Persisted, cacheable by your bridge
  and other nodes, and served through flow C. Pinned author sites are LRU-exempt up to 25 % of the
  global quota.
* **Private** — published with `public:false` (REST/MCP). The bridge keeps it for its own clients
  and marks it private. With the default `pages.cache_private=false` it lives in memory for the
  bridge session only and is dropped on restart; it is never served to peers.
* **Device-private** — the web client keeps private pages in memory for the session and refuses to
  persist them. The device cache also refuses to load a persisted entry marked private.

Operators can set `pages.cache_private=true` to persist private sites; this is a global opt-in in
v0.8 (per-site opt-in is v0.9). Even then, private sites are not served through flow C. A confirmed
factory reset clears the page store, including private data.

---

## 8. Operations and troubleshooting

| Symptom | Check | Fix |
| --- | --- | --- |
| `401` from `pack`/`publish`/`sites` | Token file moved, token rotated, wrong `--api` | Pass `--token`/`--token-file` or fix `OPENMESH_TOKEN`; restart the bridge only if the token is actually lost. |
| `pages pack` says the bridge authoring key is unavailable | No bridge at `--api`, wrong URL, or token rejected | Start the bridge (`openmesh-bridge --demo` for a local test), pass `--api`/`--token`, retry. Never put a production seed in `site.json`. |
| `pages pack` rejects a page as over the cap | `--profile`/`--region` cap is smaller than the page | Trim the page, remove blocks, pack for a faster profile, or accept the `LONG_SLOW` text-only limit. |
| `publish` returns `409` | Cached version is newer, or two manifests share a version | Bump `site.json` `version`, repack, publish again; keep the cached copy until then. |
| `publish` returns `413` | Bundle/body over the HTTP limit or the per-site/global quota | Reduce the site; clear the cache; raise `pages.max_bytes`/`pages.per_site_bytes` if disk allows. |
| `publish` returns `400` | Signature, block hash, manifest limit or address/path problem | Re-run `pages validate`; check `site.json`, page limits and the packer output. |
| `pages browse` says the site is not cached | The bridge does not have it; `browse` only reads cached pages | Run `openmesh-cli pages fetch <address> --peer <node-id>` (or press **Fetch over radio** in the web reader), then browse again. |
| Web says the bridge has no saved copy | Site not published to this bridge; nothing is pulled automatically | Publish to the bridge, or use **Fetch over radio** with a known peer and reload. |
| Android says “No peer can be asked for this site” / “No answer from this peer” | No node the engine knows is online, or the chosen peer does not have the page | Wait for an announce, choose another known peer from the retry row, or open it where it is cached. A saved verified copy stays visible. |
| Web says "failed its security check" | Signature/site-key/block-hash mismatch; refused | Do not trust the copy; ask the owner to repack/publish. A previously saved copy may still open. |
| "newer version" / "two versions with the same number" | Rollback or same-version equivocation; bridge refused both | Keep the saved copy; ask for a higher version. |
| "block cannot be served" / `block_missing` | Manifest cached but the block bytes are absent | Ask the owner to publish the complete bundle; retry when the peer/bridge has it. |
| "bridge cannot serve mesh sites yet" | Bridge older than the pages surface, or no pages route | Update the bridge; verify `/api/pages/sites` returns JSON. |
| Old bridge, web page blank, or 404 on `/api/pages/*` | Version mismatch between web bundle and bridge | Upgrade both from the same release; pages are additive and require both. |
| `pages cache` shows evictions | Global/per-site quota or site-count cap reached | Clear the cache; raise the quota; pin only author sites you need. |
| Image block renders as a placeholder | The image is not loaded until you tap **Load image**; the bridge may not have the block cached, or the page is a v0.8 site with no image assets | The placeholder consumes no airtime. Tap **Load image** when you want it; if the bridge cannot serve it, the page text and links still work. |
| `om://` link in an Android or CLI message does nothing | Message links are web-only in v1.1.0 | Copy the full address into the Pages bar or a `pages` command. In the web client the link is an explicit **Open in Pages** button with a confirmation dialog. |
| `pages serve` port is already in use | The default preview port (4321) is taken | Pass `--port <PORT>`; `--port 0` picks an ephemeral port. |

---

## 9. Deferred work

| Item | Milestone | Notes |
| --- | --- | --- |
| OpenWeb mirroring activation review | next release | [ADR-0019](../adr/0019-openweb-mirroring.md) is **accepted**; the feature is implemented opt-in/off by default and waits for the external security review before activation or a default change |
| Android bridge REST client | later | Bridge-connected catalog/mirror/settings; Android today uses its own engine, on-device cache and Public Mesh catalog hints |
| Android image-tier page fetch/render | later | Renderer support and fetching for image blocks; the asset cache API exists |
| Android passive page-block ingest and page serving | later | Today only explicit flow-C fetch plus catalog hints; the device does not serve cached pages |
| Android page device/instrumentation QA | v1.1 release gate | Page tests are JVM unit tests today |
| Message → `om://` link action on Android/CLI | later | The web client renders explicit open-in-Pages buttons; Android and CLI copy/paste |
| Deltas for image/asset changes | later | Page-level deltas only in v0.9; full republish for asset changes |
| Feeds, forms, declarative actions, signed WASM apps | v1.3 | ADR-0020 (planned); capability sandbox before any code |
| NomadNet/Micron import | v1.3 | Licence review and mapping to OMPage |

## 10. Verification notes

The v0.9 command surface in this guide was checked against the working tree with
`cargo run -q -p openmesh-cli -- pages <cmd> --help`; `pages fetch` and the `pages mirror`
subcommands were re-checked the same way for this update. No live radio or production data was
used for the fetch/mirror documentation. The fixture was packed and re-validated with
the real CLI, and a temporary demo bridge was used to exercise production pack (bridge
authoring-key/sign), publish, `sites`, `browse` and `cache clear` end to end. No production data,
real radio or user data directory was touched. REST names, quota constants, rate limits and signing
behaviour were checked against
`crates/openmesh-bridge/src/pages.rs`, `crates/openmesh-bridge/src/http/mod.rs`,
`crates/openmesh-cli/src/main.rs` and `docs/api/openapi.json`. Airtime values are computed with
`openmesh-cli airtime` from the repository's own model and are labelled as estimates. No OMP/1
wire object or golden vector changes for pages.

Related: [Pages and sites help topic](../../content/help/pages.md) ·
[User guide](user-guide.md) · [Roadmap](../ROADMAP.md) · [Troubleshooting](troubleshooting.md) ·
[Advanced cookbook](advanced-cookbook.md).
