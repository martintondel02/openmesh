# ADR 0015 — Composite storage keys and message-id ambiguity

* **Status:** proposed — deferred (not implemented in v0.7.2; no code work started). Scope: replace
  the msg_id-only bridge store with composite `(sender, msg_id)` keys plus a resumable migration and
  an explicit ambiguity policy for the msg_id-only REST/WS mutations.
* **Date:** 2026-12-08 (deferred in v0.7.2, 2026-12-13)
* **Decision record:** implementation contract for the bridge store and the REST/WS message
  endpoints; referenced from [WEBSOCKET-API.md](../architecture/WEBSOCKET-API.md) and
  `docs/api/openapi.json`
* **Related:** [ADR 0002](0002-managed-flooding.md) (flooding/TTL), [ADR 0009](0009-backbone-mode.md)
  (backbone relay), [ADR 0012](0012-remote-mcp-and-gateways.md) (activity log)

## 1. Context

The bridge stores message bodies keyed by `msg_id` alone:

```text
messages: TableDefinition<u32, &[u8]>                      // body by msg_id
history:  TableDefinition<(u8, u64, u64, u32), &[u8]>      // scope, peer/channel, sent_at, msg_id
```

`msg_id` is a per-sender 32-bit counter, not globally unique. Two peers can legitimately use the
same id (an id is authenticated as coming from a sender, but not unique across senders). The
current schema therefore has two related defects:

1. **Cross-sender overwrite.** A second sender's message with the same id replaces the first
   message body (and the `messages` row is also the target for mark-read/retry/cancel/ack paths).
   That is a data-integrity bug an untrusted peer can trigger by choosing an id.
2. **Ambiguous API.** `GET /api/messages/{id}`, `.../read`, `.../retry`, `.../cancel` and the
   corresponding WS commands take only an id, so even a correct store cannot disambiguate.

The core engine has the same shape internally (`msg_id` is the application-level dedup key for
outbound/inbound application messages). Fixing the bridge without the engine would leave the
engine's own lookup ambiguous, so this ADR covers both, in two ordered steps.

The wire format is **not** changed by this decision: the OMP/1 header always carries the sender,
and application payloads keep `msg_id` as-is. Vectors stay byte-identical.

## 2. Decision

1. **Bridge schema v2.** New redb tables keyed by the authenticated sender and id:
   - `messages_v2: (u64, u32) -> body`, where the first element is the 8-byte node id packed
     big-endian (reuse the existing `id_key` helper);
   - `history_v2: (u8, u64, u64, u32, u64) -> ...` adding the sender so identical ids from two
     senders remain distinct in the ordering index.
   - `meta.schema_version = 2`. Migration from v1 runs on open inside one write transaction per
     batch: read each v1 message, recover the sender from the stored envelope, write the v2 key,
     keep the v1 row until verification passes, then drop the old tables. Migration is resumable
     (bounded batches, schema version written last) and refuses to start on inconsistency rather
     than discarding data. A pre-migration copy of the database file is made beside it
     (`.pre-v2.bak`, 0600) and removed only after a successful verification pass.
2. **Engine API takes the sender where it matters.** Internal message lookup for application
   messages becomes `(src, msg_id)`; outbound commands (mark-read, retry, cancel, attachment
   progress) carry the sender of the message they address. Where a command truly refers to an
   outgoing message, `src` is the local node id. Duplicate-delivery suppression keeps using
   `(src, seq)` for frames and `(src, msg_id)` for application messages.
3. **REST/WS compatibility.** Message objects gain `src` (the sender node id, already present in
   most payloads as `from`). Id-addressed commands accept optional `?src=<node id>` (REST) or
   `src` (WS/JSON). Without `src`:
   - exactly one match → behave as before (backwards compatible for CLI/web/Android);
   - more than one match → `409 ambiguous_msg_id` with the candidate senders and a hint to retry
     with `src`; never pick one arbitrarily;
   - no match → the current 404.
   OpenAPI and `WEBSOCKET-API.md` are updated in the same change; `check_openapi.py` stays green.
4. **Outbound ids stay 32-bit but are generated CSPRNG-first.** Collisions are checked against
   active outgoing messages and retried (already implemented); the storage fix removes the
   integrity dependency on that uniqueness.
5. **Client updates.** Web/CLI/Android use `src` when the message has one; the fallback keeps old
   bridges working. No protocol change, no vectors.

## 3. Consequences

- A hostile peer can no longer overwrite another sender's stored message by reusing an id.
- Operators see an explicit 409 instead of silent wrong-message actions.
- Migration cost: one pass over the message table, plus a database copy; bridge startup after
  upgrade is slightly slower and needs free disk equal to the current database size.
- Internal API churn in `openmesh-core`, bridge runtime, FFI and clients; all covered by tests in
  the same change. No wire change and no golden-vector update.

## 4. Validation plan

- Fixture migration: populated v1 database with colliding ids from two senders; both survive with
  correct senders; message bodies/history order unchanged; migration idempotent on restart;
  interrupted migration resumes.
- Concurrency: two senders send id 7; both readable; mark-read with `src` affects only one;
  without `src` returns 409; retry/cancel likewise.
- Engine: application-message lookup/dedup keyed by `(src, msg_id)`, ACK routing unaffected.
- API: OpenAPI updated; integration tests for the 409 and the backwards-compatible unique path.
- Performance sanity: migration time and database size reported; no fabricated numbers in docs.

## 5. Open questions for the human owner

1. Should v2 make `src` **required** for id-addressed commands (cleaner contract, breaking for old
   clients) or keep the unique-match fallback indefinitely?
2. Is keeping a `.pre-v2.bak` acceptable, and for how long (disk usage vs rollback)?
3. Should the engine keep a compatibility path for `msg_id`-only FFI calls used by old mobile
   releases, or force a coordinated client bump?
