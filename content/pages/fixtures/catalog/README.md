# Site catalog fixture (`content/pages/fixtures/catalog/`)

**TEST FIXTURE — deterministic keys, never real identities.** This is a v0.9 **page fixture**,
not an OMP/1 protocol vector. It pins the canonical CBOR of a three-site catalog hint list, its
content id, the derived TEST keys, and two merge cases. `protocol/vectors/` is untouched.

Normative contract: [pages-catalog.md](../../../../docs/design/pages-catalog.md).

## Files

| File | What it is |
| --- | --- |
| `catalog.json` | Hand-authored source: three entries with the TEST primary key and two derived TEST keys. |
| `catalog.cbor` | Generated canonical-CBOR catalog (708 B). Do not hand-edit. |
| `expected.json` | Generated ids, hash, size, entry rendering, limits, computed size/airtime bounds and merge-case results. Do not hand-edit. |
| `README.md` | This file. |

## TEST-ONLY keys

* **Primary** — seed `0x54` repeated 32 times, byte-for-byte the same TEST key as
  `content/pages/fixtures/text-site/`. Its site key is
  `9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220`. The catalog entry for this
  site is checked against that fixture's signed manifest at replay time.
* **site-two** — fixture-only derivation
  `SHA-256("openmesh/test-only/page-catalog/site-two" || primary_seed)`.
  Site key `afed2b961a7b8b71e121eb2bff3dcdb02e18638324911000104b6106defaaa64`.
* **site-three** — fixture-only derivation
  `SHA-256("openmesh/test-only/page-catalog/site-three" || primary_seed)`.
  Site key `1ee642b0eb61ac68ada125b0085dd42431a938e0577b45caf5389def87fe055c`.

The `openmesh/test-only/...` domains are **not** protocol domains and never appear on the wire;
they exist only so the fixture can exercise three distinct keys without three magic seeds. The
derived seeds are recorded in `expected.json` for reproducibility. None of these keys may sign a
real site or a real manifest.

## What the fixture exercises

* Three entries in ascending site-key order, with and without the optional `channel`,
  `expires_ms` and `description` fields.
* The primary entry's `version`, `updated_ms`, page count (5) and page bytes (1 794) match the
  signed `text-site` manifest exactly. A catalog entry is only a hint; the signature remains the
  provenance.
* `site-two` carries the Public Mesh home-channel hint (`a16d63142854cef4`), which is public by
  construction. A catalog must never carry a private channel id. Its page count/bytes (and
  `site-three`'s) are synthetic TEST metadata for a key with no manifest; only the primary entry's
  numbers are cross-checked against a signed fixture.
* `site-three` carries an explicit expiry (one day after its author-asserted update). Expiry is a
  display hint and never invalidates a site manifest.
* Two merge cases in `expected.json`:
  * `updated` at `now_ms = 1767500000000`: one identical entry, one strictly newer site-two entry
    (version 3 → 4), one already-expired site-three entry. The expired entry is skipped; the
    tracked entry stays in the merged document.
  * `stale` at `now_ms = 1767400000000`: two identical entries plus an older site-two version.
    The stale version is rejected; the merged document is byte-identical to the base catalog.

## Computed size and airtime bounds

These are **computed estimates**, not field measurements. They use the conservative heuristic in
[pages.md §6.4](../../../../docs/design/pages.md#64-airtime-computed-estimates-and-the-honest-restatement)
(`frames = ceil(bytes / 180) + 4`, one 240-byte `MEDIUM_FAST` frame = 611 ms as stated in
[PROTOCOL Appendix A](../../../../docs/architecture/PROTOCOL.md#appendix-a--worked-sizes)):

| Object | Bytes | Chunks | Frames | `MEDIUM_FAST` airtime | `LONG_SLOW` airtime |
| --- | --- | --- | --- | --- | --- |
| This fixture | 708 | 4 | 8 | 4 888 ms (≈ 4.9 s) | 108 072 ms (≈ 1 min 48 s) |
| Hard catalog bound | 2 048 | 12 | 16 | 9 776 ms (≈ 9.8 s) | 216 144 ms (≈ 3 min 36 s) |

The `LONG_SLOW` column uses the same frame count at 13 509 ms/frame. Duty-cycle wall clock is
longer (for example, 10 % in `EU868`). A publisher MUST still apply the target profile's
`util::max_attachment_bytes` cap; on `LONG_SLOW` that is 1 080 B, so a large catalog must be
trimmed rather than truncated silently.

## Regeneration

The normal test run never writes files. Regeneration is a reviewed operation:

```text
OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core --test pages_catalog \
    regenerate_catalog_fixture -- --ignored
```

Review the diff to `catalog.cbor` and `expected.json` before committing. Changing expected bytes
is a schema change under pages-catalog.md §4 and needs the same review discipline as the page
fixtures.
