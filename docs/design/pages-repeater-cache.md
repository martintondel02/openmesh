# Opt-in repeater / room-server page cache — v0.9 contract

**Status:** proposed for v0.9 · **Applies to:** `firmware/lib/openmesh` (`om_pages`), `firmware/src`
(board wiring), `firmware/test/test_protocol`, `firmware/README.md`,
`docs/hardware/boards.md`.
**Decision record:** [ADR-0013](../adr/0013-openweb-pages.md). This note is the v0.9 cache contract
that [pages.md §8.4](pages.md#84-deferred-cachestorage-items-and-milestones) deferred.
**Related:** [pages.md](pages.md) (v0.8 OMPage contract — unchanged), [pages-deltas.md](pages-deltas.md)
(v0.9 deltas — unchanged), [PROTOCOL.md §9](../architecture/PROTOCOL.md#9-resources-images-voice-notes-long-text)
(resources), [ROADMAP v0.9](../ROADMAP.md#v09--pages-at-speed-24-focused-weeks).

> Goal: let a repeater or room server that an operator explicitly opts in answer a flow-C
> `OM/page/1 root|block` request from a small, public-only, LRU-bounded flash cache. Nothing on the
> OMP/1 wire changes: the cache stores ordinary page Attachment resources and answers with the
> existing resource/TX path.

---

## 1. What changes, and what does not

**Changes:** a firmware page cache (`PageCache`), three companion-configurable keys, a v5
`om_cfg.bin` layout with v2–v4 migration, ingest of page-MIME resources that arrive on a public
channel, a flow-C responder for cached manifests/blocks, and a factory-reset clear hook.

**Does not change:** frame MTU/header, AEAD/AAD, dedup/TTL, announce layout, `ResourceKind`,
`ResourceManifest`, page manifests or signatures, `PROTO_VERSION`, `protocol/vectors/`, the bridge
WS/REST contract, or any `crates/` code. The page MIMEs and the flow-C text grammar are exactly the
v0.8 contract ([pages.md §4.4, §6.3](pages.md#63-distribution-and-fetch-flows)).

---

## 2. Opt-in semantics

* **Off by default.** `pages.cache=0` on every board. A build or board with no cache
  (`OM_PAGE_CACHE_BYTES=0`, or no flash budget) compiles the cache out and every operation is a
  no-op; `pages.cache=1` is rejected with the existing `ConfigSet` error path.
* **Never private content.** The cache admits a resource only when **all** of these hold:
  1. the cache is enabled and the block fits one slot;
  2. the resource arrived on a channel the local node marks **public**;
  3. the resource MIME is a page MIME (`application/openmesh-page+cbor` or
     `application/openmesh-page-manifest+cbor`) and `ResourceKind` is `attachment`;
  4. the sealed blob hash matches the manifest, the blob decrypts with the channel key, and (for a
     manifest) the site's Ed25519 signature verifies.
* **Direct messages and private channels are never cached.** A direct resource addressed to the
  node, and any resource on a channel that was not marked public at setup, is forwarded/relayed as
  before and never enters the page cache. This is a privacy default, not a wire property: the
  node cannot infer “public” from a frame, so the channel's public marking is a local trust
  decision (see §3).
* **No silent caching:** disabling the cache (`pages.cache=0`) stops ingest and serving but does
  **not** erase cached bytes; `pages` clear is the explicit erase (§7).

### 2.1 How the engine knows a channel is public

The resource path **does** carry channel context: a channel resource's destination is the
channel address, so `Engine::deliverChannel`/`onFrame` know exactly which configured channel the
manifest/chunks arrived on. What a frame cannot prove is whether that channel's PSK is published.

* `ChannelConfig` gains a `public_channel` flag. It is set only by the firmware bootstrap for the
  documented default channel (`OM_DEFAULT_CHANNEL_NAME`, a deliberately public, well-known PSK),
  and may be set for the canonical Public Mesh channel when it is added locally.
* The flag is sticky across a later re-key: an unmarked update does not demote a public channel,
  and re-keying does not silently make a private one public.
* A companion-added channel is private by default. There is no wire field, companion message or
  page field that can set the flag.

**Bridge-pushed public sites.** A bridge that pushes a public site **directly** to a repeater's
node id (flow B to one node) is treated as a direct transfer and is **not** cached by the firmware
in v0.9. The safe supported push path is the public channel: a bridge that publishes the manifest
and blocks to the public channel feeds every opted-in cache in range. An explicit
`pages.mirror_site` allowlist for direct pushes is deferred to v1.0 (§8).

---

## 3. Cache unit and per-board limits

The cache unit is **one page block**: one OMPage page document or one signed manifest envelope.
A slot is a fixed **2 KiB** (`OM_PAGE_SLOT_BYTES`, `kPageSlotBytes`). Fixed slots avoid an on-flash
allocator/compaction and make dedup and LRU deterministic. Blocks larger than a slot (large pages
or image assets) are not cached by firmware in v0.9; the bridge cache still serves them.

The compiled capacity is derived from each board's **documented flash size**
([boards.md §1](../hardware/boards.md#1-support-matrix)) with a conservative policy ceiling:

```
cache_bytes = min(flash_bytes / 64, 64 KiB), rounded down to a 4 KiB step
```

| Board | Documented flash | Compiled `OM_PAGE_CACHE_BYTES` | Slots (2 KiB) | Default `pages.max_bytes` |
| --- | --- | --- | --- | --- |
| `t1000e` | 1 MiB internal | 16 KiB | 8 | 16 KiB |
| `rak4631_solar` | 1 MiB internal | 16 KiB | 8 | 16 KiB |
| `seeed_solar` | 2 MiB QSPI | 32 KiB | 16 | 32 KiB |
| `heltec_tracker` | 8 MiB | 64 KiB | 32 | 64 KiB |
| `native` (host tests) | n/a | 8 KiB | 4 | 8 KiB |

These are **policy ceilings chosen from flash size**, not endurance results. This document makes
**no claim about flash write cycles, wear-levelling lifetime or write amplification**; those remain
hardware QA (v1.0, §8).

The firmware's `StorageBackend` is `InternalFS` on the nRF52 boards and the LittleFS partition on
the ESP32. The Seeed P1's 2 MiB QSPI and the Heltec module's 8 MiB are **not** exposed by that
backend in v0.9, so the table's 32/64 KiB figures are a conservative fraction of the documented
total, not a claim that the whole documented flash is cacheable; they stay far below the internal
partition in every case. The runtime `pages.max_bytes` can only lower the compiled capacity; a
value above it is rejected, and a positive value below one slot is rounded up to one slot.

`pages.ttl` (seconds, default `0` = off) adds age-based expiry on top of LRU. The age clock is
monotonic and restarts at boot, so TTL is an in-session policy; LRU is the durable bound.

---

## 4. Ingest, dedup and integrity

1. A channel `Data` frame with `IS_MANIFEST` is decoded as a `ResourceManifest`. The engine accepts
   it as a page transfer only if the MIME is a page MIME, the size bounds hold
   (`total_len ≤ kPageBlobBytes`, `1 ≤ chunk_bytes ≤ 207`, `chunk_count == ceil(total_len /
   chunk_bytes)`, `chunk_count ≤ 16`), and the channel is public.
2. `Resource` chunks are copied into a single bounded assembly buffer; duplicate indexes are
   ignored. The receiver sends `resource_window` ACKs every 8 new chunks and a
   `resource_complete` ACK after a successful verify, respecting the airtime budget. If the
   sender's announce identity is unknown, ACKs cannot be encrypted and are skipped (the data is
   still cached only after verification).
3. On completion the sealed blob is checked against the manifest `sha256`, decrypted with the
   channel key, and then:
   * a page document is addressed by `SHA-256(plaintext)` (the OMPage block id) and stored as a
     block;
   * a manifest is parsed for `{body, sig}` + body `site`/`v` and its Ed25519 signature is verified
     over `"openmesh/v1/page-manifest" || SHA-256(body)` before storage. The site key becomes the
     routing key for `root` requests. The verified monotonic `version` is stored too: an older
     manifest, or the same version with different bytes, is refused so a replay cannot roll a site
     back to an earlier signed version.
4. **Content-addressed dedup:** storing a block whose id already exists with identical bytes only
   refreshes LRU; identical bytes are never stored twice. A same-id/different-bytes collision is
   refused rather than overwriting a verified block.
5. **Bounded assembly:** one incoming page transfer is reassembled at a time. A later manifest
   replaces an incomplete one; incomplete state and its buffer are dropped. This bounds RAM on a
   256 KiB MCU. Multi-sender assemblies are a v1.0 item.

The delta MIME `application/openmesh-page-delta+cbor` is deliberately **not** cached: a delta is
not content-addressed and its application is the bridge's verified-base operation
([pages-deltas.md](pages-deltas.md)). A future firmware delta store must not infer it from a MIME.

---

## 5. LRU, quota and eviction

* **LRU by access stamp.** Every successful `get`/`put` refreshes a monotonic 32-bit stamp. When
  the quota is full, the lowest-stamp slot is evicted before the new entry is written.
* **Quota is enforced in slots** (`pages.max_bytes / 2048`), and `pages.max_bytes` may be lowered
  live. Lowering it evicts LRU entries until the cache fits; it never grows past the compiled
  capacity.
* **TTL** (`pages.ttl`) evicts entries whose last use is older than the configured number of
  seconds; `0` disables age expiry. LRU remains the bound.
* **Eviction is logged as metadata only** (counters), never page text.

---

## 6. Persistence and atomic-write strategy

The cache uses the existing `StorageBackend` blob primitives; no HAL/API change.

```
om_pgidx.bin                 # index: magic OMPI, version, count, per-entry kind/mime/id/site/
                             # version/length/LRU stamp/last-use, CRC32
om_pg_<32 hex>.bin           # one content-addressed page block per entry (full id re-checked)
```

* **Block write:** write the block once, read it back, and compare length + bytes. A
  truncated/mismatched write is removed so it can never be indexed or served; a crash before the
  index commit leaves an unreferenced orphan, never a corrupt indexed block. No second copy is
  written, which keeps write amplification to one write per new block. The final name is 32 hex
  characters of the block id; the full id is checked on load, so a truncated name cannot serve
  different bytes.
* **Index commit:** the index is written to `om_pgidx.tmp`, read back and CRC-checked, then written
  to `om_pgidx.bin` and the temp file removed. `load()` promotes a valid temp index if the final
  file is missing (a crash between the two writes).
* **Corrupt data is dropped, not repaired.** On boot each indexed block is loaded and hashed; a
  missing/corrupt/mismatched block is skipped, so a restart after a crash loses at most that block
  and never serves altered content. Orphaned blobs from an interrupted index commit cannot be
  enumerated through the blob API (which has no directory listing); they are bounded by the number
  of interrupted saves and are reclaimed by a filesystem-level factory reset/format, not by the
  in-band cache clear.
* **Write amplification is acknowledged, not measured.** Blocks are only written when added, never
  on a hit; LRU stamps and TTL are not flushed on every access. Dirty entries are coalesced by the
  engine's 5-minute persistence timer (and flushed on `stop()` or when the cache is disabled), not
  written on every insert. The index is small and rewritten only when the entry set changes.
  Flash endurance, wear levelling and lifetime under repeated add/evict cycles remain hardware QA;
  this contract makes no wear-cycle claim.

---

## 7. Configuration, clearing and defaults

`om_cfg.bin` bumps to **v5** (101 bytes including CRC32; body 97). The v5 loader accepts v2, v3, v4
and v5; a v2–v4 file keeps the board/bootstrap defaults for the missing page keys. Corrupt/missing
files still fall back to defaults.

| Key | Values | Default | Semantics |
| --- | --- | --- | --- |
| `pages.cache` | `0`/`1` | `0` | opt-in enable; rejected when the build has no cache capacity |
| `pages.max_bytes` | `0..OM_PAGE_CACHE_BYTES` | compiled cap | runtime quota in bytes; `0` disables; above the cap rejected; below one slot rounded up |
| `pages.ttl` | `0..31536000` seconds | `0` | age-based expiry on top of LRU; `0` = LRU only; clock restarts at boot |

The companion `Config` reply gains these three keys (the generic CBOR entries array is unchanged;
the firmware-side decode capacity grows 15 → 18), and `Stats` gains `pages_blocks`, `pages_bytes`,
`pages_served`, `pages_evictions` as additive entries.

**Clearing.** `Engine::clearPageCache()` removes every block blob and the index (RAM and flash) and
resets request limiter state. It is the factory-reset hook. v0.9 firmware has no separate
factory-reset companion command (the companion `Reset` type only reboots), so board/product reset
flows must call this hook before erase; the bridge/CLI factory reset already clears the bridge page
store in v0.8. Disabling the cache is not clearing it.

---

## 8. Flow-C serving rules

A flow-C request is an ordinary direct `AppMessage` with `kind=control` and a text body:

```
OM/page/1 root  <64 lowercase hex site key>
OM/page/1 block <64 lowercase hex block id>
```

The firmware parser is exact: prefix, one whitespace run, verb, one whitespace run, 64 lowercase
hex, optional trailing whitespace, nothing else. Anything else is not a page request.

**Server rules (all enforced):**

* **Answer only cached public content.** `root` needs a cached, signature-verified manifest for
  that site; `block` needs a cached block. Every cached entry was public at ingest; the lookup
  re-checks the per-entry public flag. There is no crawl, prefetch, proxy, bridge query or
  “fetch on behalf” path. A miss is silent (the client times out after 20 s and shows its own
  no-answer state).
* **Rate limits:** at most **1 request/s** and **60 requests/min per sender**. The window is
  inclusive of 60 s, matching the bridge limiter. Syntactically valid requests count against the
  limiter even when they miss; unrelated control text does not. Limiter state is bounded to 8
  senders (oldest window reused).
* **Requester identity:** the response is a direct encrypted resource, so the responder must
  already know the requester's announce identity (its DH key). A request from an unknown node is a
  silent miss even when the block is cached; the sender's 1 req/s budget and 20 s timeout bound the
  retry behaviour.
* **Response shape:** one direct `Data` frame with `IS_MANIFEST` carrying the `ResourceManifest`
  and page MIME, followed by `Resource` frames of 180-byte slices of the sealed blob. The blob is
  sealed with the direct-message key (`resource_aad`, `sha256` over the sealed blob), exactly the
  v0.8 resource path. The response is **not** a new frame type or a new crypto domain.
* **ARQ and pacing:** at most 2 new chunks per second, `resource_window` ACKs applied to resend
  missing chunks after 3 s without progress, at most 6 no-progress repair attempts, and a 3-minute
  total cap. `resource_complete` finishes the transfer. This mirrors the v0.8 ARQ rules in a
  bounded single-transfer implementation.
* **Airtime and companion priority:** every frame goes through the existing duty-cycle token
  bucket (`transmitBudgetOk`), so a region cap (for example EU868 10 %) is respected. While a
  companion link is attached or recently active, page serving is deferred entirely: the phone's
  traffic and resource window ACKs win. One page transfer is in flight at a time; a second request
  while one is being served is dropped (the sender's 1 req/s limit plus the 20 s timeout bound it).
* **No private answer path:** the responder only reads the cache. It never uses the request to
  fetch from another node, and it never treats a *control* message as page content.

---

## 9. What remains for v1.0

* **Direct bridge-pushed public-site allowlist** (`pages.mirror_site` or equivalent) so an operator
  can opt a repeater into caching a specific site pushed directly to its node id. v0.9's honest
  channel-context rule cannot distinguish a public direct push from private content.
* **Private/encrypted cache** (explicitly opted in, separate area) — deliberately not implemented:
  “never silent caching of private content” is the v0.9 default.
* **Manifest-gated block admission** (only cache a page block that a cached, verified manifest
  references) to remove the public-channel cache-pollution vector; v0.9 admits a verified page
  block per resource and relies on the quota + LRU bound.
* **Multi-sender / multi-transfer assembly**, larger blocks and image assets, per-site quotas,
  pinned sites, and manifest/block GC after a version update.
* **Delta caching** once a verified base-application contract for firmware exists.
* **Flash-wear and endurance QA**: measured write amplification, wear-levelling/append-only index,
  lifetime under add/evict cycling, and per-board quota tuning from that data. No wear numbers are
  invented here.
* **Durable LRU/TTL metadata** flushed across reboots (v0.9 restarts TTL at boot and accepts a
  slightly stale LRU order), and a real factory-reset command in the companion API.
* **Page-transfer telemetry** (request/serve/miss counters, airtime per response) beyond the four
  additive `Stats` entries, and a size/health surface for operators.

---

## 10. Tests

Host tests in `firmware/test/test_protocol` (part of the 71-case host suite) cover:

* `test_page_cache_put_get_lru_quota_dedup`: put/get, content dedup, LRU eviction, live quota
  lowering, private-content refusal, age TTL.
* `test_page_cache_persistence_and_restart`: block+manifest round-trip through a fake storage
  backend, restart semantics, clear on a fresh boot.
* `test_page_cache_disabled_noop`: disabled and zero-quota caches never store, answer or persist.
* `test_page_flow_c_request_policy`: block/root hits, silent miss, 1 req/s and 60/min limits,
  unrelated control text, public-only lookup.
* `test_page_cache_engine_public_channel_and_flow_c`: a page manifest + block are ingested from a
  public channel, then a direct flow-C request is answered with a re-sealed resource transfer that
  the test reassembles and verifies byte-for-byte; then the cache is disabled and a fresh ingest
  is a no-op.
* `test_page_config_v4_migration`: v5 persisted layout (101 bytes), v4 downgrade keeps bootstrap
  page defaults, re-save upgrades to v5 and round-trips the keys; the companion Config reply
  carries the three keys.
* `test_board_page_cache_budget`: the documented-flash formula produces the board-class ceilings.
* `firmware/ci/host_tests.sh` also compiles `om_pages.cpp` with `OM_PAGE_CACHE_BYTES=0` to prove the
  no-cache build.
