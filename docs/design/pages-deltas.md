# OMPage block-level deltas and version manifests — v0.9 contract

**Status:** proposed for v0.9 · **Applies to:** `openmesh-core` (`pages_delta` module),
`openmesh-bridge` (delta ingest, page store, REST/WS), `openmesh-cli` (`pages pack --delta-from`
and delta export), `apps/web` (cache update/invalidations), `apps/android` (parity from v0.9),
`content/pages/fixtures/delta-site/` (golden fixture), `docs/api/openapi.json` (only if a bridge
route is added).
**Decision record:** [ADR-0013](../adr/0013-openweb-pages.md) (v0.8 pages decision; this note is
the v0.9 delta contract that ADR-0013 §7 deferred).
**Related:** [pages.md](pages.md) (v0.8 OMPage contract — unchanged), [PROTOCOL.md §9](../architecture/PROTOCOL.md#9-resources-images-voice-notes-long-text)
(resources), [ROADMAP §4.3/v0.9](../ROADMAP.md#43-targets-measured-not-promised),
[WEBSOCKET-API.md](../architecture/WEBSOCKET-API.md).

> Goal: update a **cached** signed site version by sending the new signed manifest plus only the
> page blocks that changed. A delta is **not a new wire object on the OMP/1 frame layer**: it is an
> ordinary Attachment resource payload with its own MIME type, exactly like a page block. There is
> no frame, header, `ResourceKind`, `ResourceManifest` or vector change, no new signature domain,
> and no new crypto primitive.

The v0.8 contract stays exactly as written in [pages.md](pages.md). This document adds the v0.9
delta format and the rules a receiver needs to apply it safely; where the two documents touch, the
v0.8 verification, versioning, addressing and transport rules win.

---

## 1. Why a delta, and what it costs

A full v8 transfer of the fixture site is the signed manifest plus all five page blocks. A delta
carries the same signed manifest plus only the edited page. Measured on the checked-in fixtures
(`content/pages/fixtures/text-site` v7 → `content/pages/fixtures/delta-site` v8):

| Object | Bytes | Frames (computed) | Airtime at `MEDIUM_FAST` (computed) |
| --- | --- | --- | --- |
| Full v8: manifest 567 B + five page blocks 1 771 B | 2 338 | 17 | ≈ 10.4 s |
| Delta v7 → v8: envelope 1 003 B | 1 003 | 10 | ≈ 6.1 s |
| Difference | 1 335 B (≈ 57 %) | 7 | ≈ 4.3 s |

Frames and airtime use the repository's own conservative heuristic from [pages.md §6.4](pages.md#64-airtime-computed-estimates-and-the-honest-restatement):
`frames = ceil(bytes / 180) + 4`, each frame at 611 ms (`MEDIUM_FAST`). These are **computed
estimates**, not field measurements. Actual transfers are cheaper when ACK frames are small and
more expensive when retries happen; duty-cycle wall clock is longer.

The saving comes from two rules: unchanged page blocks are never re-sent, and the manifest is
carried once instead of being fetched and then followed by a full site transfer. The cost of the
format is the mandatory signed manifest (567 B here) plus 145 B of bindings, hashes, structure and
CBOR keys. §9 restates the "typical update" target against those numbers.

---

## 2. Model and terms

| Term | Meaning |
| --- | --- |
| **Base version** | The cached, already-verified `ManifestBody` a delta applies to (its version and `SHA-256(body bytes)`). |
| **Target version** | The newer signed `ManifestEnvelope` embedded in the delta. |
| **Version manifest** | The *derived* block-level view of an update: unchanged/updated/added/removed page entries and carried/reused/stale block ids. There is **no signed version-manifest wire object**; the signed object remains the v1 site manifest. |
| **Delta envelope** (`PageDelta`) | The transported object: base binding, exact signed target manifest bytes, and the carried blocks. |
| **Carried block** | A block whose bytes travel inside the delta because the target manifest references it and the base manifest did not. |
| **Reused block** | A target block the base manifest already referenced; the receiver must have it cached. |
| **Stale block** | A base block the target manifest no longer references; evictable after the manifest swap. |
| **Overhead** | Everything in the delta that is not the embedded manifest or carried block bytes: CBOR keys and headers, the base body hash, structural fields. 145 B on the fixture. |

The relation is deliberately one-directional and content-addressed:

```text
cached v7:  ManifestBody(v7) + blocks { index₇, about, notes, visit, contact }
delta 7→8:  from_version=7, from_body_hash=SHA-256(body₇),
            manifest=Envelope(v8), blocks { index₈ }
cached v8:  ManifestBody(v8) + blocks { index₈, about, notes, visit, contact }
stale:      index₇   (unreferenced after the swap)
```

A delta never *defines* a version: it carries a complete, signed manifest. That is what keeps the
v0.8 verification story intact and makes a delta optional — a receiver that cannot or will not
apply one can always fetch the same v8 manifest and the changed blocks through the v0.8 flows, and
gets the same result.

### 2.1 What a "version manifest" is, and is not

The ROADMAP calls the v0.9 feature "block-level deltas and version manifests". In this contract a
**version manifest is a derived classification**, not a second signed object and not a second
source of authority. It is implemented as `VersionManifest` in
[`pages_delta.rs`](../../crates/openmesh-core/src/pages_delta.rs) and computed from the cached base
body and the verified target body. Two signed manifests claiming the same version would create an
equivocation surface the v0.8 contract does not have; this design deliberately avoids that.

---

## 3. Which blocks are carried

1. **Only changed or new page blocks.** The carried set MUST be exactly
   `target page blocks − base blocks` (sets of 32-byte block ids). The receiver enforces set
   equality, so:
   * an unchanged page is referenced by the target manifest and MUST NOT be carried;
   * a block already present in the base version under another page path is reused, not carried;
   * a target page block that is missing from the delta is an error (`delta is missing a block`);
   * a block the target manifest does not reference is an error (`delta carries a block the target
     manifest does not need`).
2. **Removed pages are not represented explicitly.** The target manifest simply omits them; the
   receiver derives the removed paths and the now-stale blocks by comparing the two manifests
   (§10). This keeps the delta small and avoids a second source of truth for the page list.
3. **No asset/image blocks.** v0.9 deltas are page-level. A target manifest that adds an asset-only
   block cannot be reached by a page delta; the receiver returns `Unimplemented` and the caller
   falls back to a full manifest + asset transfer (image tiers are a separate v0.9 flow). A block
   referenced by both a page entry and an asset entry is a page block for this rule and may be
   carried if it is new.
4. **At most eight carried blocks** (`MAX_DELTA_BLOCKS = limits::MAX_PAGES_PER_SITE`), sorted by
   ascending raw block id. Duplicate block ids are rejected.
5. **The bytes are the transported bytes.** A carried block is the exact page document or asset
   payload, byte-for-byte; re-encoding it (JSON vs CBOR) would change its block id (pages.md §4.4).

---

## 4. Wire schema (canonical CBOR)

### 4.1 CDDL

```cddl
page-delta = {
  v:              1,                       ; delta format major version
  from_version:   uint,                    ; base manifest version
  from_body_hash: bstr .size 32,           ; SHA-256(base body bytes)
  manifest:       bstr,                    ; exact canonical ManifestEnvelope bytes (signed target)
  blocks:         [* delta-block],         ; ascending block id, <= 8
}

delta-block = {
  block: bstr .size 32,                    ; SHA-256(bytes)
  size:  uint,                             ; byte length of bytes
  bytes: bstr,                             ; exact block bytes
}
```

Field order is normative for the encoder. The keys are text strings, like the rest of OMPage v1,
so unknown keys remain ignorable by older readers (pages.md §4.4).

| Field | Type | Rule |
| --- | --- | --- |
| `v` | uint | MUST be `1`. A reader refuses any other version instead of guessing. |
| `from_version` | uint | MUST equal the cached base manifest version at apply time. |
| `from_body_hash` | 32-byte bstr | MUST equal `SHA-256` of the cached base body bytes (the exact canonical bytes a v1 packer emits). |
| `manifest` | bstr | Exact `ManifestEnvelope::to_bytes()` output for the target; MUST be ≤ 2 048 B and verify against the site key. |
| `blocks` | array | Exactly the target's new page blocks; ≤ 8; unique; ascending `block`. |
| `block` | 32-byte bstr | `SHA-256(bytes)` and a page-entry block id of the target manifest. |
| `size` | uint | MUST equal `len(bytes)` and the target page entry's `size`. |
| `bytes` | bstr | Exact carried bytes. |

### 4.2 Canonical and deterministic encoding

The same rules as pages.md §4.4, applied to the delta:

* definite lengths only; no indefinite-length items, tags, floats or `null`;
* integers only; booleans are not used;
* map entries in schema order; no duplicate keys;
* carried blocks sorted by ascending **raw 32-byte** block id (not hex text, which sorts the same
  for lowercase hex but is defined on bytes); the encoder sorts, the decoder may normalize an
  unsorted input into the same order;
* duplicate block ids are rejected rather than merged;
* `size` is redundant with `len(bytes)` on purpose: it is a cheap pre-check and mirrors the
  manifest entry, and a mismatch is rejected (`delta block size does not match its byte length`);
* the embedded `manifest` is the **exact canonical envelope bytes**. Verification hashes the
  received body bytes, never a re-encoding (pages.md §5.3). A packer that only has a verified
  `(body_bytes, signature)` pair reconstructs the canonical envelope deterministically.
* unknown keys in the delta envelope are tolerated by readers, but they are **not authenticated**
  by the embedded signature. They cannot affect the applied result: the carried set must equal the
  target's new page blocks, every carried block must hash to its id, and every id must match a
  target page entry. Anything else is rejected before a write.

`PageDelta::canonical_bytes()` is the only encoder; `PageDelta::decode()` is the reader. The
**delta id** is `SHA-256(canonical delta bytes)`, exposed as `PageDelta::id()`. It is a transport
dedup/diagnostic id only: no manifest references it, no signature covers it, and it MUST NOT be
used to decide whether a delta is trustworthy.

### 4.3 Size of the envelope

`MAX_DELTA_BYTES = 4 096` is chosen as twice `MAX_MANIFEST_ENVELOPE_BYTES`: a delta never costs
more than two full manifests in metadata. Decoders reject an oversized envelope **before**
allocating block buffers; the packer additionally applies the profile cap (§9.2). The fixture delta
is 1 003 B with a 567 B manifest and a 291 B carried block; the remaining 145 B are bindings,
hashes and CBOR structure.

---

## 5. Signature and domain: reuse `openmesh/v1/page-manifest`

**A delta has no signature of its own and adds no signing domain.** The authority is the embedded
target `ManifestEnvelope`, verified exactly as in v0.8:

```text
signature = Ed25519(site_sk, "openmesh/v1/page-manifest" || SHA-256(target_body_bytes))
```

Why reuse instead of defining `openmesh/v1/page-delta`:

1. **No new crypto domain.** AGENTS.md and ADR-0013 require a spec + ADR for every new domain. The
   v0.8 domain already binds the site key, target version, index path, every page path/title/hash/
   size and the asset list. A delta needs nothing beyond that to prove what the target version is.
2. **No re-encoding and no second authority.** A delta-domain signature over a *patch* would force
   the receiver to reconstruct the full target body byte-exactly and re-encode it, contradicting
   pages.md §5.3 ("verification needs no canonical-CBOR implementation"). It would also let a site
   publish two signed objects that claim the same version and disagree — an equivocation surface
   the v0.8 design does not have.
3. **Optional by construction.** Reusing the manifest signature means a delta is exactly
   `manifest + changed blocks` in one resource. A receiver that ignores deltas still verifies the
   same manifest and blocks through the v0.8 path; there is no downgrade or feature-negotiation
   flag that changes what is trusted.
4. **The unsigned delta fields are applicability selectors only.** `from_version` and
   `from_body_hash` answer "does this delta apply to my cache?". Tampering with them either matches
   the receiver's cache (no effect on what is installed) or fails the base check. They can never
   make an older or different target acceptable, because the target is authenticated by the site
   key and the version state against the cache (§7).

### 5.1 Threat analysis

| Attack | What the attacker changes | Result |
| --- | --- | --- |
| Forge/replace target content | `manifest` body or signature | Ed25519 verification fails, or the body hash/site key mismatches → reject, no write |
| Splice another site's manifest | `manifest` from site B | Address site key ≠ body site → reject |
| Swap a carried block | `blocks[i].bytes` or `block` | `SHA-256(bytes) ≠ block`, or the id is not a target page block, or the set differs → reject |
| Add an unreferenced block | append `blocks` | set equality with the target's new page blocks fails → reject |
| Strip a needed block | remove `blocks[i]` | missing-block check fails → reject |
| Redirect to a different base | `from_version` / `from_body_hash` | cache binding fails, or the target version state is still evaluated against the cache → reject |
| Replay an old delta | resend v7→v8 bytes | cache is v8: the base binding rejects (the delta names v7), or "not newer" if re-based; cache is v9: rollback reject |
| Downgrade via delta | target older than cache | rollback reject (same rule as a full manifest) |
| Cross-site block reuse | point a block id at another site's bytes | hash + manifest reference check fails for different bytes; equal bytes are the same content address and legitimately shareable |
| Unsigned-field smuggling | unknown keys in the delta map | ignored by readers and unable to change the applied block set; no effect |

The delta envelope is therefore a **transport optimisation with no trust of its own**. Its worst
failure mode is a denial (rejected, cache untouched), never a forged page.

---

## 6. Applying a delta to a cached version

### 6.1 Preconditions

The receiver has:

* the cached, already-verified base manifest (`VerifiedManifest`, body bytes + signature record);
* the base version record (`CachedManifestVersion`: version and body hash, pages.md §5.4);
* the set of block ids the cache still holds (the content-addressed page store);
* the site key from the address (`om://<site-key>/…`), not from the delta.

A first-contact receiver (no cached manifest) MUST NOT apply a delta. There is no base to bind to
and no version history to check; it fetches/accepts the full target manifest and bundles instead.

### 6.2 Algorithm

The implementation is `PageDelta::apply` in
[`pages_delta.rs`](../../crates/openmesh-core/src/pages_delta.rs). A receiver MUST perform these
checks, in this order, before committing anything:

1. **Bound** — reject `len(delta) > 4 096`, `blocks.len() > 8`, a manifest `> 2 048 B`, duplicate
   block ids, `size ≠ len(bytes)` or `size ≠ manifest entry size`.
2. **Verify the target manifest** against the site key from the address
   (`verify_manifest`): format version 1, structure/limits, body-site match, Ed25519 signature over
   `SHA-256` of the exact received body bytes.
3. **Base binding** — `from_version` MUST equal the cached version and `from_body_hash` MUST equal
   the cached body hash. A delta built from a different copy (including the other side of an
   equivocation) cannot apply.
4. **Version state** — compute `verified.version_state(Some(&cached))`. Only `Newer` may proceed.
   `Rollback`, `Equivocation`, `SameVersion` and `FirstContact` are rejected (§7).
5. **Version manifest** — compute the base→target diff (`VersionManifest::diff`): page entry
   classification and the `carried`, `reused`, `stale` block sets.
6. **Carried blocks** — the carried set MUST equal `VersionManifest::carried_blocks` exactly. Each
   carried block MUST be a page block of the target manifest, have the manifest's `size`, and hash
   to its `block`. Asset-only new blocks are rejected (`Unimplemented`), not silently ignored.
7. **Cache completeness** — every target block not carried MUST be present in the cache
   (`reused_blocks`); a missing block aborts the update rather than installing an incomplete
   version.
8. **Commit atomically** — write/verify the carried blocks first, then swap the site record
   (version, body hash, manifest bytes, path→block map) and only then expose the new version.
   Keep the previous manifest/body record and the stale blocks for the grace period (§10). A crash
   before the swap leaves the old version intact; a crash after it leaves only unreferenced blocks,
   which are evictable.
9. **Report** the result: verified target manifest, full target block set, carried/reused/stale
   blocks and the page-level change list. Never log page text (metadata only).

If any check fails, the cached version is untouched. The operation is atomic from the caller's
point of view: either a complete target version or no change.

### 6.3 Errors and user-visible behaviour

The core returns the existing error variants; bridges map them to the v0.8 UX states
(pages.md §7.5):

| Condition | Core result | UI (beginner wording) |
| --- | --- | --- |
| Wrong base version/hash | `Malformed("delta base …")` | "This update is for a different saved copy. Get the full version instead." |
| Signature/site mismatch | `Signature` / `Malformed` | "This site's content failed its security check." + cached copy |
| Tampered/missing/extra block | `Malformed("block hash …"/"missing a block"/"does not need")` | "The update was incomplete; your saved copy is unchanged." |
| Rollback | `Malformed("rollback")` | "The copy you have is newer than what this node is offering." |
| Same version, different body | `Malformed("equivocates")` | "This site published two different versions with the same number." |
| Replay / not newer | `Malformed("base version")` or `Malformed("not newer")` | No error banner; the site is already current |
| Oversized / overfull / asset block | `PayloadTooLarge` / `Malformed` / `Unimplemented` | "This update is too big for this app/radio. Get the full version." |

Diagnostics in advanced mode may show version, body hash, block ids, bytes and frames; never page
text.

### 6.4 Version monotonicity

* On the wire, a delta's target version MUST be strictly greater than `from_version`.
* Authors SHOULD emit `target = base + 1`. A larger jump is valid when intermediate versions were
  never published (or the author chooses to skip), and a receiver whose cache matches the stated
  base applies it.
* A receiver whose cache is between the base and the target cannot apply the delta (base binding
  fails) and falls back to the full target manifest/bundle. It does not guess an intermediate
  state.
* A receiver whose cache is newer rejects the target by the normal rollback rule; version numbers
  are author-monotonic, not a global clock.

---

## 7. Rollback, equivocation and replay

These are the v0.8 rules (pages.md §5.4), applied with the cached record; a delta adds no new
exception.

| Cache state | Delta target | Required behaviour |
| --- | --- | --- |
| Empty | any | Do not apply a delta; accept the full manifest (trust-on-first-use, pages.md §5.4) |
| v7, body hash B7 | v8, valid signature, base 7/B7 | Verify, apply, swap atomically, mark old blocks stale |
| v7, body hash B7 | v7 (same body) | Reject as a replay/no-op; cache unchanged |
| v7, body hash B7 | v6 | Reject as rollback (base binding also fails) |
| v8, body hash B8 | v8, body hash B8′ ≠ B8 | Reject as same-version equivocation; never overwrite |
| v9 | v8 | Reject as rollback |
| v7, body hash B7 | v8, but delta built from v6 | Reject: base version/hash mismatch |
| v7, body hash B7 | v8 with a different target body than the one the delta blocks belong to | Carried-set/hash checks fail; reject |

Notes:

* **Replay is idempotent by rejection.** Delivering the same delta twice does not corrupt the
  cache: the second application is rejected by the base binding (the delta names v7, the cache is
  v8) or, if the caller re-bases it, as `SameVersion` (same body hash). It is not an error the user
  needs to see; a bridge may log a duplicate at debug level.
* **Equivocation is never resolved automatically.** If a site signs two different bodies with the
  same version, the receiver keeps the cached copy and surfaces the warning. A delta carrying the
  other body is rejected before any block is written.
* **`updated_ms` is display metadata only.** It does not order versions and cannot override the
  signed `version` (pages.md §5.4).
* **A delta cannot upgrade from an unverified cache entry.** `base` must be a `VerifiedManifest`;
  the bridge stores only verified manifests.

---

## 8. Transport: MIME, resources, and what a receiver requests

### 8.1 Carrier

| Property | Value |
| --- | --- |
| MIME | `application/openmesh-page-delta+cbor` (37 bytes) |
| Payload | the canonical `page-delta` CBOR of §4 |
| Resource `kind` | `ResourceKind::Attachment` (no new kind, no new `ResourceManifest` field) |
| Chunking/ARQ/pacing | unchanged OMP/1 resource path (`PROTOCOL.md` §9) |
| Firmware | unchanged; the MIME fits the existing 48-byte buffer and is opaque to the firmware |
| `protocol/vectors/` | untouched; no `PROTO_VERSION` change |

The MIME starts with `application/openmesh-page`, so the bridge's existing page-MIME predicate
([`pages.rs`](../../crates/openmesh-core/src/pages.rs), `is_page_mime`) already claims it. A bridge
MUST branch on the delta MIME **before** the page-block branch:
a delta is a container, not a single content-addressed block, and its own `SHA-256` is a transport
id that no manifest references. Storing a delta as a page block would make it appear fetchable
under an id that no page can ever need.

### 8.2 Push/publish (the v0.9 path)

Deltas are sent like any attachment resource: the author's bridge (or, once mirroring is specified
under ADR-0019, a mirror) sends one to a serving bridge or subscriber that it knows is behind. The receiving side verifies and applies it to
its cache. This is the flow that the "typical update" numbers in §1 describe. It is explicit and
rate-limited by the same resource/send rules as any attachment; it is not a crawl, and a receiver
never asks for a delta it did not opt into.

### 8.3 Pull and the request grammar (out of scope in this slice)

A delta is always reconstructible from the v0.8 flow-C objects: request the manifest with
`OM/page/1 root <site-key>` and the changed block with `OM/page/1 block <block-id>` (pages.md §6.3).
So a receiver that has no delta can still reach the same v8 state using only v0.8 requests. This is
why the core slice does not add a request verb.

A *base-hash-bound* delta request would need the site key (64 hex), the base version and the base
body hash (64 hex) plus a verb; the fixed parts alone exceed the §6.3 80-character request budget
(computed: `"OM/page/1 delta "` 16 + 64 + 1 + up to 20 + 1 + 64 = 166 characters). Adding one is a
v0.9 bridge/flow-C contract change with its own rate-limit and privacy rules — deliberately not
part of this core slice. Until then, pull uses root+block, push uses the delta MIME.

### 8.4 Integration obligations

| Component | What it must do (not implemented by this core slice) |
| --- | --- |
| `openmesh-bridge` page store | Detect the delta MIME, verify/apply with `PageDelta::apply` against the stored verified base record and block set, write carried blocks before swapping the site record, reject/ignore a delta whose base does not match, and run stale-block GC (§10). Never expose a delta as a block or a chat attachment. |
| Bridge REST/WS | If deltas are accepted over the API, add a token-authenticated, confirm-gated route (proposed `POST /api/pages/delta`, body = base64 canonical delta) **and** update `docs/api/openapi.json` + `scripts/check_openapi.py`. A WS `page_site` event after the swap is enough; no new event shape is required. This route is a proposal, not normative in this note. |
| `apps/web` | Do not reimplement Ed25519/CBOR in JavaScript. Either let the bridge apply the delta and refresh the cached page set through existing REST (`GET /api/pages/sites/:key`), or delegate verification to the bridge/WASM. On any refresh, replace the site record only after the bridge reports the new verified version; drop stale page records and keep unchanged page bodies. |
| `apps/android` | Replay `content/pages/fixtures/delta-site/` in the JVM suite; apply through the bridge (or a future core/FFI surface), not a second verifier. The fixture is also a renderer-parity input for the v8 pages. |
| `openmesh-cli` | `pages pack --delta-from <base.ompb>` (proposed verb) reads the verified base bundle, packs the target site, computes the carried set, and writes the canonical delta CBOR (`.ompd` or `delta.cbor`) with the delta MIME; it MUST refuse when the target is not newer or when an asset block would be needed. `pages validate` can report the delta size and band. |
| MCP | No new tool in this slice. A future `pages_delta` read tool must not expose page text in the activity log. |

### 8.5 Bridge implementation note (v0.9 bridge half)

The v0.9 bridge slice implements the receiver obligations of §8.4 without changing this contract:

* **MIME routing.** `crates/openmesh-bridge/src/pages.rs` exposes `is_delta_mime`; the runtime checks
  it before the manifest/block branches. A delta arrives as an ordinary `Attachment` resource (or
  the REST route below), is never treated as a page block and is never stored under its own hash.
* **Apply.** `PageStore::ingest_delta(bytes, public, now)` decodes with `PageDelta::decode`, verifies
  the cached base envelope with `verify_manifest`, collects the cached block ids, and calls
  `PageDelta::apply`. Wrong base version/hash, rollback, replay, equivocation, a tampered target or
  carried block, missing/extra blocks and an incomplete cache all abort before any write.
* **Commit.** Carried blocks are written content-addressed first, then the exact target envelope
  and site record are swapped in one redb transaction. `pinned`, `private` and `source` are preserved;
  a delta never changes a site's privacy class. Old blocks become unreferenced with the existing
  60 s `UNREFERENCED_GRACE_MS` and are deleted only when no cached site (including a session site)
  references them. The normal per-site/global quotas and LRU eviction apply.
* **Private sites.** With `pages.cache_private=false`, a private delta and its blocks live only in
  the session cache and are dropped on restart. The session record keeps the exact signed envelope
  so the next delta can verify its base.
* **WS/REST.** A successful apply emits the existing `page_site` and `page_cache` events. The
  token-authenticated, confirm-gated `POST /api/pages/delta` route of §8.4 is implemented as
  `{"confirm":true,"delta":"<base64 canonical PageDelta bytes>"}` → `200`
  `{ok,site,version,index,applied:{updated,added,removed,reused,stale},bytes}` (`bytes` is the
  canonical delta envelope size); `400` malformed or
  verification failure, `401` unauthenticated, `409` base/version/hash, rollback, replay,
  equivocation, missing base or incomplete cache, `413` delta/body or quota. `openapi.json` and
  `WEBSOCKET-API.md` document the route.
* **CLI.** The CLI delta publish (`pages publish <delta.ompd>`) sends exactly the canonical
  `PageDelta::canonical_bytes()` output from §4, base64-encoded, as the `delta` field of that JSON
  body with `"confirm":true`; no extra wrapper, compression or re-encoding. The CLI refuses a
  non-newer target or an asset-only carried block (the core already returns those errors).

This note records the implementation; the normative format, verification and version rules remain
§§3–7 above.

---

## 9. Bounds, profile caps, and the honest size restatement

### 9.1 Chosen bounds

| Bound | Value | Why |
| --- | --- | --- |
| `MAX_DELTA_BYTES` | 4 096 B | Twice the 2 KiB manifest hard cap; a delta never carries more than two manifests' worth of metadata. Checked before allocation. |
| `MAX_DELTA_BLOCKS` | 8 | One per page (`MAX_PAGES_PER_SITE`); no asset blocks in v0.9 deltas. |
| Manifest envelope | ≤ 2 048 B | Unchanged from pages.md §4.2. |
| Carried block | must fit the delta and the target profile cap | Unchanged page limits; the packer checks the profile. |
| Typical carried payload | 100–800 B | The ROADMAP §4.3 band, measured on changed-block bytes (see §9.3). |

These are **chosen** limits, not measurements. They exist so a hostile delta cannot force a large
allocation or an unbounded number of block writes. A delta is never split: when an update exceeds
the bound (for example several large pages changed at once), the sender falls back to a full
target manifest plus ordinary block transfers. Multi-delta/split updates are out of scope.

### 9.2 Profile interaction

`util::max_attachment_bytes(profile, region)` still caps a single resource payload (pages.md §6.2).
A delta is one resource payload, so the packer MUST apply the cap:

* `MEDIUM_FAST` cap 12 KiB: the fixture delta fits with room to spare;
* `LONG_SLOW` effective cap 1 080 B: the fixture delta (1 003 B) fits, but an edit of a 400 B page
  would be 1 112 B (computed, §9.3) and MUST be rejected for that profile;
* fallback on a cap miss: send the full target manifest and the changed block as two ordinary
  resources, or ask the author for a faster profile. Never truncate a delta.

### 9.3 Computed sizes on the fixture

Measured from the checked-in bytes (`expected.json`):

| Quantity | Bytes |
| --- | --- |
| v7 base envelope | 567 |
| v8 target envelope (embedded) | 567 |
| Changed index block carried | 291 |
| Delta bindings/keys/structure (overhead) | 145 |
| **Delta envelope** | **1 003** |
| Full v8 transfer (envelope + five page blocks) | 2 338 |
| Saving | 1 335 (≈ 57 %, computed) |
| Delta frames / airtime at `MEDIUM_FAST` | 10 / ≈ 6.1 s (computed) |
| Full-transfer frames / airtime | 17 / ≈ 10.4 s (computed) |

The arithmetic is exact for this fixture:

```text
delta = target manifest envelope (567) + overhead (145) + changed block bytes
      = 712 + changed block bytes
```

Consequences, all computed from the same measured constants:

* fixture edit (291 B block) → 1 003 B;
* a same-size edit of the smallest v7 page (314 B) → 1 026 B;
* a same-size edit of the largest v7 page (400 B) → 1 112 B.

So on a five-page site, **the whole delta is below 1 KiB only when the changed page block is
311 B or smaller** (712 + 311 = 1 023 B). That is not a property of the format; it is the price of
carrying a complete signed manifest (567 B here) plus mandatory bindings.

### 9.4 Restating "typical update 100–800 B" — owner decision (2026-12-15)

**Confirmed:** the honest payload+envelope phrasing below is the accepted metric. ROADMAP, the
pages design and the fixture notes now say "100–800 B of changed content; ≈1 KiB signed delta
envelope". No compact delta format is planned unless field data says it matters.

The ROADMAP §4.3 target says "typical update (status, post, sensor): 100–800 B delta", and the v0.9
exit criterion says "typical update < 1 KiB". This contract measures the **carried block payload**
against the 100–800 B band (291 B on the fixture, within it) and the **whole delta envelope**
against the < 1 KiB exit criterion (1 003 B on the fixture, met; up to 1 112 B for the largest page,
not met by arithmetic). The 800 B upper bound cannot be met by a whole delta whose signed manifest
alone is 567 B unless the changed page is 88 B or smaller, which is not a typical page.

This is a restatement, not a reinterpretation. The owner should choose one:

1. **Accept the metric as stated here**: "carried payload 100–800 B; whole delta ≈ manifest +
   payload + 145 B, < 1 KiB for typical edits". Update ROADMAP §4.3 and pages.md §8.4 accordingly;
   or
2. **Fund a compact delta v2** (shorter CBOR keys or a signed patch with its own domain and a
   byte-exact body reconstruction rule) to remove the 567 B manifest from the envelope. That is a
   new schema/domain decision and must not be slipped into this slice.

No field measurement is claimed. The airtime figures are the documented conservative heuristic
(pages.md §6.4), not wall-clock measurements.

---

## 10. Stale-block GC semantics

After a successful swap, the version manifest's `stale_blocks` are exactly the base blocks the
target manifest no longer references. Rules:

* **Mark, do not delete immediately.** Blocks stay readable for a grace period so a concurrent
  read of the old version does not fail. The bridge's existing `UNREFERENCED_GRACE_MS = 60 s`
  ([`pages.rs`](../../crates/openmesh-bridge/src/pages.rs)) is the pattern; core is IO-free and
  only returns the list.
* **Content-addressed, not version-addressed.** A block may be shared by other pages of the same
  site, by an earlier version that is still pinned, or by another cached site with identical
  bytes. Delete only when the store's reference count is zero across every live manifest/site
  record.
* **Pinned/author sites** follow the v0.8 quota exemption (pages.md §8.3); a delta update of a
  pinned site may keep its previous version record for diagnostics without keeping every old
  block.
* **The previous manifest body/envelope** is not part of `stale_blocks` (a manifest body is not a
  block its own pages reference). The bridge decides whether to keep the previous verified
  manifest record for "what changed" diagnostics; it is metadata, not page content.
* **Private sites**: when `pages.cache_private=false`, the update and its GC happen in the
  session-only area and everything is dropped on restart. Enabling the private cache does not
  change the delta rules, only where the bytes live.
* **Never GC live blocks**: a failed apply, a rollback, an equivocation or an oversized delta must
  leave the cache byte-identical.
* **Repeaters do not run this in v0.9.** Repeater/room-server caching with flash quotas and wear
  levelling is a separate v0.9 deliverable; this section only defines the GC input a bridge
  maintains.

---

## 11. Out of scope (do not infer from this note)

* Any OMP/1 frame, header, MTU, AEAD/AAD, dedup/TTL, announce-layout or `PROTO_VERSION` change, and
  any `protocol/vectors/` regeneration. Deltas are Attachment MIME payloads.
* Any new `ResourceKind` or `ResourceManifest` field, and any firmware change.
* A new signature domain (`openmesh/v1/page-delta` is **not** defined).
* Asset/image deltas and image tiers; a delta that would need a new asset block falls back to a
  full transfer.
* Repeater/room-server page caching, per-board quotas, flash-wear policy.
* Site catalog/announce, discovery, mirroring, takedown (v0.9 under ADR-0019).
* Flow-C request grammar changes, including a `delta` verb (v0.9 bridge contract).
* Compression, dictionaries or any new dependency (the format is plain canonical CBOR).
* Web/Android renderer changes and any second verifier implementation.
* Manifest v2 or changes to the v0.8 manifest, signature, versioning or addressing rules.

---

## 12. Tests, fixtures and gates

The core slice ships:

* [`crates/openmesh-core/src/pages_delta.rs`](../../crates/openmesh-core/src/pages_delta.rs) —
  `PageDelta`, `DeltaBlock`, `VersionManifest`, `AppliedDelta`, canonical encode/decode, bounds,
  application and rejection rules.
* [`crates/openmesh-core/tests/pages_delta_fixtures.rs`](../../crates/openmesh-core/tests/pages_delta_fixtures.rs)
  — fixture replay: canonical round-trip, apply(v7 + delta) == full v8 manifest and block set,
  changed-block detection, unchanged blocks not re-sent, exact size arithmetic, and the eight
  negative classes (tampered block/manifest, wrong base version/hash, replay, rollback,
  equivocation, oversized/overfull, wrong site, missing cached block).
* [`content/pages/fixtures/delta-site/`](../../content/pages/fixtures/delta-site/README.md) — the
  checked-in v7→v8 fixture (`delta.cbor`, the embedded envelope, the one carried block,
  `expected.json`). Regeneration is a reviewed, opt-in operation; the default test run writes
  nothing.
* `docs/design/pages.md` §8.4/§10 and ADR-0013 §7 point here; the v0.8 contract text is otherwise
  unchanged.

Gates:

1. `cargo fmt --all -- --check`, `cargo clippy -p openmesh-core --all-targets -- -D warnings`,
   `cargo test -p openmesh-core`.
2. `python3 scripts/check_docs.py` from the repository root (all relative links resolve).
3. `git diff --exit-code -- protocol/vectors` — byte-identical; no regeneration.
4. Bridge/CLI/web/Android suites once their delta work lands; this note does not claim they pass.

---

## 13. Open owner decisions

1. **The 100–800 B metric** (§9.4): accept "carried payload 100–800 B, envelope < 1 KiB for
   typical edits" and update ROADMAP/pages.md, or fund compact delta v2. This slice implements
   option 1's numbers without changing the published wording.
2. **Bridge API surface**: whether deltas are pushed only (flow B/attachment) or also accepted via
   a new confirm-gated REST route. A route needs `openapi.json` + `check_openapi.py` in the same
   change.
3. **Web offline apply**: bridge-applied (recommended, no JS crypto) versus a client-side verifier
   (needs WASM/FFI, not plain JS).
4. **CLI verb**: `pages pack --delta-from <base.ompb>` and the local delta file extension/container
   are proposals; if the container is not the raw delta CBOR, it needs its own MIME and fixture.
5. **Flow-C `delta` request** (base-hash-bound pull): deferred above §8.3; needs a bridge/flow-C
   contract change and privacy review.
