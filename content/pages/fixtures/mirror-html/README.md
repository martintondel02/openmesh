# Mirror sanitizer fixtures (`omp-mirror-html/1`)

Checked-in HTML → expected canonical-CBOR fixtures for the bridge OpenWeb mirror
(`docs/design/pages-mirroring.md` §4.10, ADR-0019). The default test run only reads these files;
changing an `expected.cbor` is a sanitizer-profile change: bump the profile id, review every
fixture and amend the ADR. `expected.json` carries the sanitizer options, title, truncation flag
and block id used by `crates/openmesh-bridge/tests/mirror.rs`.

| Fixture | Purpose |
| --- | --- |
| `text-article/` | Title, headings, paragraphs, list, quote, code, table, links, image alt, dl/details. |
| `dropped-active/` | Scripts, styles, forms, iframe/SVG/media, event handlers, `javascript:`/`data:` links, hidden nodes. |
| `tables/` | 1/2/4/6 columns, 0/1/16/20 rows, over-limit cells, caption before table, truncation. |
| `links/` | Same-site rewrite, `om://` preservation, external text, blocked schemes, fragments. |
| `limits/` | 64-block/over-limit text/output cap: explicit "Shortened copy" callout last. |
| `text-safety/` | Bidi/control removal, entities, CRLF, `<br>`, decomposed Unicode, long unbroken text. |
| `provenance/` | Mandatory first "Mirrored copy" callout and host/path title fallback. |

The fixtures are examples for tests, not mirrored content: no network is used and no source is
fetched.
