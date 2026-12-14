# OMPage v1 golden page fixtures (`content/pages/`)

These are **page fixtures**, not OMP/1 protocol vectors. They pin the bytes and metadata of the
OpenWeb / OMPage v1 page format so the Rust core, the web renderer and (from v0.9) the Android
renderer replay the same documents. `protocol/vectors/` is untouched by this feature.

Normative contract: [`docs/design/pages.md`](../../docs/design/pages.md) and
[ADR-0013](../../docs/adr/0013-openweb-pages.md). Golden page fixtures are described in
pages.md §10.2; changing expected bytes is a schema change that needs an ADR amendment and a
reviewed regeneration.

## Layout

```
content/pages/
  ompage-v1.schema.json          # JSON Schema for the authoring/interchange JSON form
  README.md                      # this file
  fixtures/text-site/
    site.json                    # fixture metadata: test key, version, updated_ms, index, pages
    pages/*.json                 # authoring form of each page (the human-editable source)
    blocks/*.cbor                # canonical CBOR page documents, as transported
    manifest-body.cbor           # canonical CBOR manifest body (the signed bytes)
    manifest-envelope.cbor       # canonical CBOR envelope { body: bstr, sig: bstr(64) }
    expected.json                # generated metadata: site key, hashes, sizes, page entries
  fixtures/delta-site/          # v0.9: v7 -> v8 delta fixture (see its README.md)
    site.json                    # v8 target metadata plus the base directory/version
    pages/*.json                 # authoring form of the complete v8 site
    blocks/index.cbor            # the one carried (changed) page block
    manifest-body.cbor           # canonical CBOR v8 manifest body
    manifest-envelope.cbor       # canonical CBOR v8 signed envelope
    delta.cbor                   # canonical page delta v7 -> v8
    expected.json                # generated hashes, sizes, block classification, negative cases
```

The manifest references each page by `SHA-256(blocks/<path>.cbor)`. Page JSON and page CBOR are
different transported bytes and therefore have different block ids (pages.md §4.4); the fixture
uses CBOR, the default bundle encoding.

## Test key (TEST ONLY)

The text-site fixture is signed with a deterministic test seed, never a real identity:

* seed: `0x54` repeated 32 times (`5454…54`, see `site.json`)
* site key: full 32-byte Ed25519 public key, `9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220`
* manifest version 7, `updated_ms` `1767225600000` (author-claimed metadata, display only)

This key is public and must never be used to sign a real site. The tests assert the seed is
clearly marked as test-only.

## Replay

`cargo test -p openmesh-core --test pages_fixtures` rebuilds every page from its authoring JSON,
checks the canonical CBOR bytes, block ids, sizes and manifest signature, and verifies
`expected.json`. The fixture is checked in; the default test run never writes files.

## Regeneration (reviewed, opt-in)

Only run this after a reviewed change to `ompage-v1.schema.json` or the authoring JSON:

```console
OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core --test pages_fixtures \
    regenerate_text_site_fixture -- --ignored
```

Review the resulting diff of `blocks/*.cbor`, `manifest-body.cbor`, `manifest-envelope.cbor` and
`expected.json` before committing. Never hand-edit the generated files.

## Deferred fixture sets

pages.md §10.2 also lists `all-blocks/`, `forward-compat/`, `limits/`, `tamper/` and
`text-safety/` fixture sets. Those cases are currently covered as in-memory unit tests in
`crates/openmesh-core/src/pages.rs`; the checked-in fixture trees and their expected semantic
render trees should land with the web reference renderer and the Android parity work so both
renderers replay the same tree.
