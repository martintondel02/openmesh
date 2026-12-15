# ADR 0015 — Composite storage keys and message-id ambiguity

* **Status:** proposed — bridge step 1 implemented behind schema v2; owner acceptance + engine step
  2 still pending. Scope: replace the msg_id-only bridge store with composite `(sender, msg_id)`
  keys plus a resumable migration and an explicit ambiguity policy for the msg_id-only REST/WS
  mutations.
* **Date:** 2026-12-08 (deferred in v0.7.2, 2026-12-13; bridge step 1 implemented 2026-12-15)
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

## 6. Implementation note — bridge step 1 (2026-12-15)

Implemented in `crates/openmesh-bridge` without an OMP/1 wire or golden-vector change. Step 2
(engine lookup/dedup keyed by `(src, msg_id)`) is **not** part of this slice and remains open.

* **Schema.** `messages_v2: (u64, u32) -> body` with the sender packed as the existing 8-byte
  big-endian `id_key`; `history_v2: (u8, u64, u64, u32, u64) -> body` adds the sender after
  `(scope, peer/channel, sent_at, msg_id)`. `meta.schema_version` is stored as a big-endian `u64`
  and is written as `2` only in the transaction that drops the legacy tables. A fresh database
  writes version 2 directly and never creates the v1 tables.
* **Migration.** On open, a v1 database is validated read-only first: every legacy history row
  must parse as a `StoredMessage`, match its key, carry a non-zero `from` sender and have a
  `messages` row; every `messages` row must match its derived history entry. Any mismatch aborts
  the open with a "refusing to migrate" error before a byte is changed. The migration then copies
  the database to `<db>.pre-v2.bak` (mode `0600` on Unix; an existing copy is kept), rewrites the
  rows in write transactions of at most 256 rows, verifies that every legacy history row and
  every distinct `(sender, msg_id)` reached v2, and atomically drops `messages`/`history` while
  writing `schema_version = 2`. It is idempotent: a restart mid-way rewrites already-copied rows
  and finishes; the `.bak` is removed only after verification commits. Colliding ids from two
  senders both survive because the legacy *history* rows carry the full record; the old
  `messages` table (which kept only the last body) is not the migration source. v1 persisted the
  decoded `StoredMessage` JSON rather than raw envelopes, so the sender is recovered from its
  `from` field (the authenticated OMP header source captured at receive time); no core, wire or
  golden-vector helper change is required.
* **API policy.** `message` and `group_message` payloads gain `src` (the authenticated sender,
  identical to `from`). `mark_read`, `retry`, `cancel_message` and `delete_message` accept an
  optional `src` (WS/JSON) or `?src=<node id>` (REST). Without `src`: exactly one match behaves as
  before; more than one match returns `409 ambiguous_msg_id` (REST) or an `error` envelope
  (`code: "ambiguous_msg_id"`) for WS with `candidates` listing every sender; no match keeps the
  existing 404 (mark-read keeps its historical 200 no-op for unknown ids). Malformed `src` is a
  400. The bridge never selects a candidate arbitrarily. A local delete's `message_update` also
  carries `src` so clients can route it. There is no `GET /api/messages/{id}` route in the current
  bridge, so the policy applies to the id-addressed mutations that exist.
* **Store API.** Bridge-internal lookups now take the sender explicitly
  (`get_message(sender, msg_id)`), resolve id-only commands through `lookup_message(msg_id, src)`,
  and the runtime uses the local node id for outbound/ack/resource-cancel paths and the event peer
  for inbound attachments. Application-message dedup in `openmesh-core` is unchanged (step 2).
* **Validation.** Unit tests cover the v1 → v2 fixture with two senders sharing an id, ordering,
  interrupted-batch resumption, inconsistency refusal, fresh-database v2 and retry duplicates;
  `crates/openmesh-bridge/tests/composite_keys.rs` repeats the migration checks against real v1
  redb files; `crates/openmesh-bridge/tests/api.rs` covers the 409/unique fallback, `src`-scoped
  mark-read/retry/cancel/delete and the `src` field on REST/WS message payloads. No performance or
  database-size numbers are claimed.
