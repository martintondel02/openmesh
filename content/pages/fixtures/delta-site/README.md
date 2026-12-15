# OMPage v0.9 delta fixture (`content/pages/fixtures/delta-site/`)

This is a **page fixture**, not an OMP/1 protocol vector. It pins the exact bytes of a block-level
page delta from the checked-in v7 `text-site` fixture to a v8 version that changes one page. The
Rust core replays it in `crates/openmesh-core/tests/pages_delta_fixtures.rs`; web/Android renderer
tests only need `expected.json` and the page blocks.

Normative contract: [`docs/design/pages-deltas.md`](../../../../docs/design/pages-deltas.md) (v0.9)
and [ADR-0013](../../../../docs/adr/0013-openweb-pages.md). Changing expected bytes is a schema
change and needs a reviewed regeneration.

## Layout

```
delta-site/
  site.json                 # v8 target metadata: test key, base dir/version, updated_ms, pages
  pages/*.json              # authoring form of the complete v8 site (5 pages)
  blocks/index.cbor         # the ONE carried page block (the edited index page)
  manifest-body.cbor        # canonical CBOR v8 manifest body (the signed bytes)
  manifest-envelope.cbor    # canonical CBOR v8 envelope { body: bstr, sig: bstr(64) }
  delta.cbor                # canonical CBOR page delta v7 -> v8 (MIME below)
  expected.json             # generated hashes, sizes, block classification, negative cases
  README.md                 # this file
```

The v7 base is **not duplicated**: it is `content/pages/fixtures/text-site/` (`version: 7`, same
TEST-ONLY key). The delta carries only the changed page; the other four page blocks are referenced by
the v8 manifest and reused from the cached v7 site. `blocks/` therefore contains exactly one file,
and the fully applied v8 bytes are the four unchanged blocks in `text-site/blocks/` plus
`delta-site/blocks/index.cbor`. The expected semantic result is the complete v8 authoring form in
`pages/*.json`; the Rust test rebuilds the canonical blocks from it and checks that
`base + delta` reaches exactly that manifest and block set.

Delta MIME: `application/openmesh-page-delta+cbor` (37 bytes, below the firmware's 48-byte MIME
buffer). The delta is an ordinary Attachment resource payload; it is not a frame, manifest or
resource-kind change.

## Test key (TEST ONLY)

Same deterministic key as `text-site`: seed `0x54` repeated 32 times, site key
`9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220`. Never use it for a real site.

## v8 edit

`pages/index.json` corrects the water time and tightens one sentence:

* v7: "Water is available at the hut until 20:00. The ridge path is open; the spring below the hut
  is the last reliable refill before the pass."
* v8: "Water is available at the hut until 18:00. The ridge path is open; the spring is the last
  refill before the pass."

The canonical v8 index block is 291 B, the v8 manifest envelope 567 B and the whole delta 1003 B
(291 B payload + 567 B signed manifest + 145 B delta bindings/keys/structures). A full v8 transfer
(manifest + all five page blocks) is 2338 B, so the delta saves 1335 B (≈ 57 %, computed). See
`expected.json` for the exact hashes and sizes.

The ROADMAP §4.3 update target is met by the **carried block payload** (291 B); the complete signed
envelope is **1 003 B**, and both numbers are now stated together (owner-confirmed phrasing,
2026-12-15).
The whole envelope is 1003 B: the mandatory signed target manifest dominates. The v0.9 exit
criterion "typical update < 1 KiB" is met on this fixture (1003 B), but it is arithmetic, not luck:
delta size = 567 (manifest) + 145 (bindings) + changed block size, so an edit of the largest fixture
page (400 B) would be 1112 B. See pages-deltas.md §9 for the restatement the owner should confirm.

## Negative cases

`expected.json` records the eight rejection classes exercised by the Rust test. They are derived in
memory (never checked in as bytes) so the fixture tree stays small:

| Case | Mutation | Required result |
| --- | --- | --- |
| `tampered-carried-block` | flip one byte of a carried block | reject: block hash ≠ manifest entry |
| `tampered-target-manifest` | flip one byte of the embedded target body | reject: Ed25519 signature fails |
| `wrong-base-version` | `from_version` ≠ cached version | reject before any write |
| `wrong-base-body-hash` | same version, different `from_body_hash` | reject before any write |
| `replay-same-version` | re-apply the delta to an already-v8 cache | reject as a no-op/replay |
| `rollback-older-target` | target v8 while the cache is v9 | reject as a rollback |
| `equivocation-same-version` | target v8A while the cache is a different v8B | reject, never overwrite |
| `oversized-and-overfull` | >4096 B envelope, >8 blocks, missing/extra carried block, wrong site key, missing cached block | reject; never a partial apply |

A delta has **no signature of its own**. The authority is the embedded v8 manifest (domain
`openmesh/v1/page-manifest`) plus SHA-256 of every carried block; the unsigned `from_*` fields only
select applicability. Tampering any of them fails closed. See pages-deltas.md §5.

## Replay

```console
cargo test -p openmesh-core --test pages_delta_fixtures
```

The test rebuilds the v8 pages from authoring JSON, verifies the checked-in manifest and delta
bytes, applies the delta to the verified v7 base and checks that the result equals the full v8
manifest and block set, that unchanged blocks are not re-sent, and that every negative case is
rejected. The normal test run never writes files.

## Regeneration (reviewed, opt-in)

Only after a reviewed change to `site.json` or `pages/*.json`:

```console
OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core --test pages_delta_fixtures \
    regenerate_delta_site_fixture -- --ignored
```

Review the diff of `blocks/index.cbor`, `manifest-body.cbor`, `manifest-envelope.cbor`, `delta.cbor`
and `expected.json` before committing. Never hand-edit the generated files.
