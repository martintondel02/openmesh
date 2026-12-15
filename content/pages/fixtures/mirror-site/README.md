# Mirror-site fixture (TEST ONLY, v0.9)

A one-page URL-mirrored site that pins the optional additive manifest key `mirror` from
[ADR-0019](../../../../docs/adr/0019-openweb-mirroring.md) and
[pages-mirroring.md §5](../../../../docs/design/pages-mirroring.md#5-signing-manifest-provenance-and-no-impersonation).
This is a page fixture, not an OMP/1 protocol vector; `protocol/vectors/` is untouched.

* `site.json` — TEST-ONLY descriptor: deterministic seed `0x4d` repeated 32 times, version 1,
  page list and the expected `mirror` provenance.
* `pages/index.json` — authoring JSON of the mirrored page. Its first block is the mandatory
  "Mirrored copy" callout (pages-mirroring.md §5.6).
* `blocks/index.cbor` — canonical CBOR page bytes.
* `manifest-body.cbor` / `manifest-envelope.cbor` — canonical manifest body (with `mirror` after
  `assets`) and its Ed25519 envelope. The signature uses the existing
  `openmesh/v1/page-manifest` domain; there is no mirror-specific domain.
* `expected.json` — generated hashes, sizes, page entry and provenance. `mirror_map_size` is the
  canonical-CBOR byte length of the `mirror` map (the contract budget is 1 024 B).

The fixture key is public and TEST-ONLY: never sign a real mirror with it.

## Regeneration

The fixture is checked in; the default test run never writes files. After a reviewed change to the
manifest schema or this page, regenerate with:

```text
OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core regenerate_mirror_site_fixture -- --ignored
```

Review the bytes in the diff before committing.
