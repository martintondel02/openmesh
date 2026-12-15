# ADR 0015 — Composite storage keys and message-id ambiguity

* **Status:** **accepted** (2026-12-15) — bridge step 1 (schema v2) and engine step 2 implemented
  and covered by tests; owner accepted the design and the compatibility policy. The engine keeps a
  compatibility layer for old FFI callers (ADR §5 item 3) indefinitely for now. Scope: replace the msg_id-only bridge store with composite `(sender, msg_id)`
  keys plus a resumable migration and an explicit ambiguity policy for the msg_id-only REST/WS
  mutations.
* **Date:** 2026-12-08 (deferred in v0.7.2, 2026-12-13; bridge step 1 and engine step 2 implemented
  2026-12-15)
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
(engine lookup/dedup keyed by `(src, msg_id)`) is **not** part of this slice; it was implemented
separately in §7.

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

## 7. Implementation note — engine step 2 (2026-12-15)

Implemented in `crates/openmesh-core` (engine), `crates/openmesh-ffi` and the bridge runtime call
sites, without an OMP/1 wire or golden-vector change. The bridge store/HTTP layer from step 1 is
unchanged; `protocol/vectors/` stays byte-identical.

* **Engine bookkeeping.** `Engine::pending_msgs` is now keyed by `(NodeId, u32)`; locally-originated
  direct messages store `(local node id, msg_id)`, so an outgoing id lives in a local-only
  namespace and cannot collide with an inbound message that shares the number. `retry_message_from`
  and `cancel_message_from` look up by that explicit key. `retry_message`/`cancel_message` remain as
  compatibility wrappers that pass `Engine::node_id()`; no caller is forced onto the new methods.
* **Attachment/resource ownership.** `OutgoingResource` carries an explicit `owner` node id
  (always the local node for outgoing transfers). Cancellation removes only resources whose
  `(owner, msg_id)` matches the addressed sender, so a foreign sender with a colliding id cannot
  stop a local attachment. `res_id` stays the transfer handle on the wire; attachment progress
  events are unchanged (`ResourceProgress { peer, res_id, ... }` plus the local message id known to
  the embedder).
* **ACK routing.** Delivery/read handling looks up the pending entry under `(local node id,
  ack.msg_id)` and still verifies that the authenticated ACK source (`frame.src`) is the original
  direct recipient before clearing it. Read receipts keep the bounded recipient association and
  the `(to, msg_id)` re-ack throttle unchanged. A peer's ACK for its own same-numbered message
  cannot acknowledge a local message, and vice versa.
* **Dedup.** Frame suppression remains `(src, seq)` in `DedupCache`; application-message suppression
  remains `(src, msg_id)` (`seen_msgs`), now also used consistently by the sender-aware retry/cancel
  lookups. Nothing on the wire encodes the extra key component.
* **FFI compatibility path.** Existing methods keep their signatures and Android-visible names:
  `cancelMessage(msgId)` and `retryMessage(msgId, nowMs)` default to the local node id (correct for
  outgoing messages, which the local node always owns). `markRead(msgId, nowMs)` keeps the
  historical unique-match behaviour: exactly one known sender for the id behaves as before, none
  keeps the `UnknownPeer` error, and two or more return `InvalidArgument` listing the candidate
  senders instead of silently acknowledging the last one (the ADR §2.3 policy). New sender-aware
  methods `cancelMessageFrom(src, msgId)`, `retryMessageFrom(src, msgId, nowMs)` and
  `markReadFrom(src, msgId, nowMs)` are additive. The FFI's internal `received_from`,
  `incoming_attachments` and read-receipt correlation all use `(sender, msg_id)` keys, so two
  senders' identical ids keep distinct read-receipt and attachment metadata. `send_attachment`
  needs no sender argument: it always originates a local message/transfer.
* **Bridge runtime.** The single engine message call site (`cmd_cancel_message`) now calls
  `cancel_message_from(record.from, msg_id)`; the resolved sender is the local node for outgoing
  records. HTTP/REST/WS and the composite store are already sender-qualified from step 1 and were
  not modified.
* **Owner-facing items still open.** ADR §5.3 is answered for this slice by keeping the compatibility
  path indefinitely (not by forcing a client bump); the owner can still decide to require `src`.
  The new FFI methods change generated UniFFI bindings on the next Android build — `apps/android`
  was intentionally not edited or regenerated here. Old clients that hit an ambiguous `markRead`
  id now get an error rather than an arbitrary acknowledgement; no wire or database migration is
  involved.
* **Validation.** Unit tests cover sender-scoped retry/cancel, attachment-cancel ownership,
  per-sender application dedup and local-only outbound ids; the core integration suite covers two
  senders sharing an id (both surface, each replay is suppressed independently, both receive ACKs
  from the same receiver); FFI tests cover the legacy no-sender methods, ambiguous/unique
  `markRead`, sender-aware read receipts and per-sender attachment metadata. ACK-routing tests
  (`direct_acks_require_msg_ref_and_original_recipient`) stay green. No performance or
  database-size numbers are claimed.
