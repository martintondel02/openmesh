# DEBUG_REPORT

**Repository:** `openmesh` on `main`, release tree for v0.7.2 (audit fixes based on `fc72340`,
through `023620f`; plus the v0.7.2 end-game fixes for startup-token redaction, atomic installer
binaries and `kick_peers`)
**Date:** 2026-12-13
**Scope:** full-repository audit (Rust core/bridge/CLI/FFI/media, web, firmware, Android, installer/Docker)
**Method:** baseline gates → multi-agent audit → one verified patch at a time with targeted regression tests → full gate after each patch.

> **Git status: committed.** All audit fixes are committed on `main` (`v0.7.1` tag `75f2370` →
> `origin/main` `fc72340` → `023620f`; 109 commits from the tag to `023620f`) and ship in
> **v0.7.2**, together with the end-game fixes recorded in §3 items 5–6 and §3b. This report is the
> audit record, not an outstanding review request; §5 is kept as a historical commit plan.

---

## 1. Baseline (before any change)

| Gate | Result |
| --- | --- |
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --workspace --all-targets -- -D warnings` | pass |
| `cargo test --workspace --all-targets` | pass |
| Golden vectors (`gen_vectors` + byte comparison) | no drift |
| Simulator (`cargo run -q -p openmesh-sim`) | 6/6 scenarios pass |
| Web `pnpm build`, `pnpm test` | pass (394 tests at baseline) |
| `check_docs.py`, `check_help.py`, `check_openapi.py` | pass |
| Firmware host tests (`firmware/ci/host_tests.sh`) | 53 cases / 3,689 assertions |
| Bridge `--features real-serial` tests | pass |
| `pnpm audit --prod` (web) | no known vulnerabilities |
| `cargo audit` | **not installed** — Rust advisory scan skipped |

The repository was green before changes. Every defect below is a gap the existing tests did not
cover; each fix adds a regression test.

---

## 2. Fixed issues

### 2.1 Critical

**C1 — WASM image encoder freed an allocation with the wrong layout (UB).**
`into_c_buffer` leaked a `Vec<u8>` and `om_image_free` rebuilt it with
`Vec::from_raw_parts(ptr, len, len)`. Encoders routinely return capacity > length, so any image
encode could free with an incorrect layout. Fixed by exposing an exact-size boxed slice and
freeing the same `Box<[u8]>` layout; also rejects lengths > `u32::MAX`.
Files: `crates/openmesh-image-wasm/src/lib.rs`. Regression: excess-capacity ownership test.

**C2 — WASM voice encoder had the same ownership/layout bug.**
Same leak/free mismatch (`Vec` → `Box<[u8]>` with `len` only). Fixed identically.
Files: `crates/openmesh-voice-wasm/src/lib.rs`. Regression: excess-capacity ownership test.
Both fixes verified by real `wasm32-unknown-unknown` release builds.

**C3 — Remote panic on an empty resource manifest.**
A manifest with `total_len = 0`, `chunk_count = 0`, `sha256(empty)` passed validation, completed
immediately, and `&blob[1..]` panicked on the empty blob. Any authenticated peer or channel member
(including a Public Mesh participant) could crash a bridge/phone engine. Fixed by requiring
`total_len >= 1 + SEAL_OVERHEAD` (the payload flag + nonce prefix + AEAD tag), preserving valid
empty-plaintext resources. Files: `crates/openmesh-core/src/engine.rs`.
Regression reproduces the original panic and now asserts a dropped frame + `invalid resource
manifest` event.

**C4 — Corrupt identity seed silently rotated the node identity.**
`load_or_create_seed` treated malformed content (and any read error) as first run, logged a warning
and overwrote `identity.key` with a new random seed — contacts and history then referred to a
different node. Now only `NotFound` creates a seed; invalid content or read failures return an
actionable error without modifying the file. Files: `crates/openmesh-bridge/src/token.rs`.
Regression covers invalid hex, invalid UTF-8, and byte-for-byte file preservation.

**C5 — Firmware StoreOffer/StoreWant remote memory corruption.**
`decodeIdsMap` reset `count` once but capped each duplicate `ids` array independently, so two
16-entry arrays wrote past `ids[16]` — remotely triggerable via unauthenticated clear-text
StoreOffer/StoreWant frames. Fixed by rejecting duplicate `ids` keys, rejecting arrays > 16, and
keeping a cumulative bounds check before every write. Files:
`firmware/lib/openmesh/src/om_messages.cpp`. Regression includes the proven 16+16 duplicate
payload, guard canaries, 16-boundary acceptance, 17 rejection, and an `Engine::onFrame` case.

### 2.2 High

**H1 — Attachment MIME could inject HTTP response headers.**
A remote `ResourceManifest.mime` flowed unchanged into `Content-Type:` on attachment GET,
permitting stored CRLF response-header injection (and malformed legacy rows). Added bounded,
ASCII-only MIME validation (type/subtype + token/quoted-string parameters, so
`audio/ogg; codecs=opus` still works), HTTP 400 for invalid uploads, and
`application/octet-stream` fallback for legacy invalid rows at read time.
Files: `crates/openmesh-bridge/src/attachments.rs`, `src/http/mod.rs`.

**H2 — Third-party ACKs could cancel another recipient's retries; stale resource ACKs could
complete a different payload; the bridge trusted bare `msg_id`.**
Core consumed `pending_msgs[msg_id]` without checking the sender, and resource ACKs without the
manifest `msg_id`. The bridge updated stored delivery state for wrong-peer/incoming/cancelled
rows. Fixed by binding delivered/read ACKs to a bounded, expiring original-recipient association,
requiring clear `msg_ref == ack.msg_id`, requiring resource `res_id + msg_id + sender` to match,
and rejecting wrong-peer/incoming/cancelled transitions before persistence.
Files: `crates/openmesh-core/src/engine.rs`, `crates/openmesh-bridge/src/runtime.rs`.
Regressions cover forged third-party acks, mutated refs, stale resource acks, valid
delivered→read, and cap/expiry/reset of the association.

**H3 — Resource ids repeated after restart, allowing stale ACKs to mark new media delivered.**
Core/FFI derived resource ids from the identity + a counter that was not snapshotted, so a restart
reissued the same ids; a receiver's retained completion could then ack a different new payload
without bytes. Fixed by generating random non-zero ids from the existing OS CSPRNG, skipping
active ids (no snapshot schema/wire change), and by rejecting duplicate manifests that differ in
manifest contents or channel, including for completed and chunk arrivals.
Files: `crates/openmesh-core/src/resource.rs`, `src/engine.rs`, `src/lib.rs`,
`crates/openmesh-ffi/src/lib.rs`. Regressions: injected candidate sequences, active collision,
completed collision, cross-channel collision, restart/different-payload.

**H4 — Companion-app TX bypassed duty-cycle and critical-battery limits.**
`originateFromApp` queued frames directly, so `duty=0` / exhausted budget / critical battery did
not stop app traffic (the primary Android/bridge path). Fixed by applying the existing budget and
power gates exactly once before queue insertion, with counters/airtime updated only after success.
Files: `firmware/lib/openmesh/src/om_engine.cpp`. Tests: duty 0, deterministic exhaustion (exact
accepted count/airtime to detect double-charging), critical battery, announce exception.

**H5 — Firmware CBOR length overflow caused out-of-bounds reads.**
`readLength` cast `uint64 → size_t` unchecked and `readText`/`readBytes` used wrapping
`pos + len` checks; `UINT64_MAX` lengths validated and callers read outside the slice, including
on unauthenticated companion input. Fixed with range checks before narrowing/addition, plus the
identical writer addition pattern. Files: `firmware/lib/openmesh/src/om_cbor.cpp`.
Tests run on native 64-bit **and** an executed 32-bit i386 build for the 2^32 path, through
`CborReader`, OMP AppMessage and CRC-valid companion Hello/Tx parsing.

**H6 — CLI printed the bridge token on failed WebSocket connects.**
The connect error formatted the full URL, which contains the appended token (or a token already
provided in `--ws`). Fixed by rendering a query/fragment-free display URL in errors; the webhook
helper now shares the same redaction. Files: `crates/openmesh-cli/src/main.rs`.
Regression connects to a closed local port with a marker token and asserts the error chain
contains no marker.

**H7 — CLI silently downgraded HTTPS/WSS to plaintext.**
`api_base` mapped `wss://` to `http://`, and the raw HTTP helpers stripped `https://` before
writing `Authorization` over a plain TCP socket. Without adding a TLS dependency, secure schemes
are now rejected before connecting or writing credentials; `ws://`-derived bases keep `http://`
and loopback HTTP is unchanged. Files: `crates/openmesh-cli/src/main.rs`. Regression proves an
`https://` base opens no connection (capture listener sees nothing) and that `wss://` is not
downgraded.

**H8 — CLI reported attachments delivered on an interim ACK.**
`send --attachment` exited 0 on any matching ack (including per-window `resource_window`) or the
announcement's delivery `message_update`, before chunks arrived. Fixed with an explicit completion
classifier: text completes on `delivered`/`read`; attachments only on `resource_complete` or
`delivered == true && attachment.progress == 1.0`; cancellation and unrelated ids never complete.
Files: `crates/openmesh-cli/src/main.rs`. Regression covers the full event sequence.

**H9 — Web Help leaked the bridge bearer token to the static app host.**
Bundled/static `index.json` and topic fetches reused the live options, so on split origins the
full-control bridge token was sent to the static host (demo loads also attached a saved token).
Static fetches now clone options with `token: null`; only explicit `/api/help*` calls authenticate.
Files: `apps/web/src/lib/help.ts`. Regression records request headers per URL for live-failure
fallback and demo loads.

**H10 — Live Join Channel crashed the UI / created an `undefined` channel.**
The bridge replies to `join_channel` with a correlated `channels` snapshot, but the client awaited
`ChannelCreatedData`, then read `undefined` `channel_id`/`name` into the active thread. Fixed by
parsing the snapshot, selecting the newly appeared or unambiguous same-name channel, refusing
ambiguous/missing matches with a clear error, and aligning the demo transport to the live reply
shape. Files: `apps/web/src/store/app.ts`, `apps/web/src/lib/mock/transport.ts`,
`apps/web/src/store/__tests__/channelJoin.test.ts`.
Regressions cover fresh join, idempotent re-join, public flag, ambiguous, missing, and the demo
wire shape.

**H11 — OBB client accepted an unauthenticated downgrade and ignored the `node=` pin.**
A token-configured client accepted `auth:"open"` from a rogue endpoint, and a supplied `node=` was
never enforced. Fixed by refusing open mode when a token is configured (before sending auth),
rejecting a welcome identity that differs from the challenge, enforcing the configured node pin
before registering the peer, and treating an undecodable configured token as a config error.
Files: `crates/openmesh-bridge/src/transport/backbone/wire.rs`,
`src/transport/backbone/client.rs`. Scripted handshake tests cover downgrade, tokenless open,
and mid-handshake identity change. Full cryptographic server authentication remains an OBB/2
spec decision.

**H12 — MCP setup output leaked the backbone token in nested commands.**
Only the top-level `connection_string` was redacted; the setup steps embed the same string in
`openmesh-bridge join '<url>'`, and redaction missed `token` when it was the first query
parameter. Fixed with query-aware, percent-encoded-key-aware redaction shared with link/status
views, recursively applied to every string in the MCP setup payload.
Files: `crates/openmesh-bridge/src/mcp.rs`, `src/transport/backbone/mod.rs`.
Tests scan the full serialized tool response (token-first/middle/last, encoded key, nested
commands).

**H13 — A cancelled bridge message could be retried and go back on air.**
`retry` only checked `outgoing`, not `cancelled`. Fixed by rejecting retries for cancelled rows
before any engine/transport work; late ACKs remain blocked by H2. Files:
`crates/openmesh-bridge/src/runtime.rs`. Regression sends, cancels, retries over WS and asserts a
`bad_request` error, no re-emission, and unchanged terminal state.

### 2.3 Medium

**M1 — A lost/truncated attachment could never be repaired by re-upload.**
`put` returned existing metadata on SHA match without checking the payload file, so re-uploading
identical bytes reported success while reads/retransmits stayed broken. The early return now
requires a regular payload with the expected size; otherwise the normal temp+rename path repairs
it. Files: `crates/openmesh-bridge/src/attachments.rs`. Tests: missing file and truncated file.

---

## 3. Unresolved / flagged issues

These need a product, wire, migration or key-management decision, so they were **not** changed
automatically. Severity is from the audits; each has file references in the working notes. Status
notes below say what later landed; §3b and §3c record the fixes applied afterwards, and the "Still
open" list at the end of §3b is the authoritative open set at v0.7.2.

### Security / architecture
1. ~~**Identity seed stored in plaintext** (`bridge/src/token.rs`) contradicts `PROTOCOL.md`
   §Security ("MUST encrypt at rest"); 0600 is not encryption.~~ **Fixed in v0.7.2 by `d7cffdc`**:
   the bridge seals the seed in a versioned XChaCha20-Poly1305 envelope when a key file is
   configured (`OPENMESH_IDENTITY_KEY_FILE`), migrates v1 plaintext identity-preservingly and fails
   closed on a missing/wrong key or tampering ([ADR 0014](docs/adr/0014-identity-seed-encryption-at-rest.md),
   accepted). The no-key plaintext fallback still works but is deprecated and must be required off
   for new installs by v1.0.
2. **OBB authentication is shared-token only.** A self-claimed client `node_id` with a valid HMAC
   passes, so allowlists do not stop a token holder spoofing an allowlisted id; the server is not
   cryptographically authenticated to the client. Requires an OBB contract revision (identity
   proof, server proof, vectors).
3. **Bridge stores messages keyed by bare `msg_id`** (`bridge/src/store.rs`), while OMP identity is
   `(src, msg_id)`; group history also omits sender. Two valid senders using the same id overwrite
   rows. Requires a composite-key migration and an explicit ambiguity policy for the msg_id-only
   WS/REST mutation APIs.
4. **Android**: cross-sender message/attachment overwrite (Room keys by id only), logcat prints
   message-body prefixes, channel PSKs persisted in Room/invite URLs, non-atomic attachment
   persistence that can delete the last good payload, fire-and-forget transport `tryEmit` drops,
   and a reset/persistence race. Android sources were audited (187 JVM tests passed during the
   audit). Partially patched since: channel invite URLs/PSKs are Keystore-wrapped in v0.7.2 and the
   feature work merged after v0.7.1 touched the Android media/conversation code; the cache-key,
   logging, atomicity and reset-race items remain open (ADR 0017).
5. ~~**OBB token rotation does not revoke established peers**, and MCP `kick_peers` is ignored; spec
   text conflicts over whether old sessions must drop immediately.~~ **Fixed for v0.7.2**: rotation
   still only invalidates the old token for new handshakes by default, but
   `POST /api/backbone/token/rotate` and WS `backbone_rotate_token` accept `{"kick_peers": true}` to
   disconnect every established peer through the existing per-peer kick path, MCP
   `openmesh_rotate_backbone_token` forwards the flag, and BACKBONE/WEBSOCKET-API now state the
   default explicitly.
6. ~~**Plaintext token in daemon startup logs**: `backbone` prints the full setup (including token)
   on every start, and under systemd that persists in the journal.~~ **Fixed for v0.7.2**: the full
   setup payload is printed only on first run or with an explicit `backbone --print-setup`; routine
   restarts print a non-secret summary (listen/auth/public host, where the token lives, how to print
   it deliberately).
7. **Gateway HMAC has no timestamp/replay window**, so a captured signed body can be replayed
   (rate-limited); needs an explicit contract decision.
8. **Active content**: a valid `text/html`/SVG attachment is still served inline with its declared
   type. The default web UI fetches to a Blob (no direct navigation XSS found), but a
   `Content-Disposition: attachment`/allowlist policy should be decided explicitly (MIME header
   injection itself is fixed by H1).

### Reliability / resource limits
9. **Unbounded incoming resource state and store-frame growth**: partial transfers never expire and
   the store capacity counts logical groups, not frames/bytes, so a peer can retain many partial
   transfers or thousands of same-group chunk frames. Needs per-transfer/per-peer/global
   byte+count budgets and last-activity pruning.
10. **StoreOffer starvation/collision**: offers always truncate the same first 16 ids (no rotating
    cursor) and `seen_refs` is keyed only by `u32`, so two senders sharing an id suppress each
    other. The clean fix needs `(src,msg_ref)` offer tuples (wire/spec change); a conservative
    no-wire re-request is possible.
11. **First direct message near the MTU can omit a required identity hint** when it does not fit,
    so an unknown recipient drops it. Suggested fix: use the existing long-text resource path
    (needs a delivery-semantics decision).
12. **PROTOCOL §11 origination limit is only applied to announces**; data/resources/repeats can
    exceed `max_frames_per_min`. A centralized limiter changes pacing behavior and should be
    specified first.
13. **StoreWant replay is destructive before transmission is confirmed** (`store_.take` then
    `queueTx`); duty rejection/full outbox/TX failure loses the envelope permanently.
14. **Firmware frame sequence is persisted only when the store queue is dirty**, so normal client
    traffic can reuse `(src, seq)` after reboot for up to 30 min. Needs a wear-safe high-watermark
    design.
15. **Firmware corrupt identity handling**: `main.cpp` still treats an unreadable seed as first
    boot and overwrites it (unlike the Rust bridge fix in C4); storage backends remove/truncate
    before writing, risking loss on power failure. Needs a staged/atomic storage design.
16. **Firmware RNG fallback** uses a deterministic SHA-256 chain when SoftDevice RNG fails; it must
    fail closed instead (identity/nonces), which is a safety/UX trade-off decision.
17. **Oversize attachments report success but never transfer**: upload cap is 32 MiB while the core
    resource cap is 256 KiB, and send logs the failure then persists a queued row. Suggested fix:
    reject at send time with `too_large`.
18. **HTTP/MCP/transport hardening gaps**: unauth HTTP slowloris/allocation limits, per-IP
    backbone limiter map growth, MCP HTTP write-budget reset per POST and unbounded SSE streams,
    legacy TCP head-of-line blocking with no per-peer deadlines, and an unbounded raw serial SLIP
    buffer.
19. **Silent sync truncation** (~2000 messages, no cursor/truncated flag) needs a pagination
    contract.
20. **Non-atomic secret-bearing config writes** (`backbone.json`, gateway config, token rotation
    publishes memory before persistence) can lose config or lock the operator out on error.

### Installer / deployment
21. `scripts/install.sh` recursively deletes a configurable `OPENMESH_WEB_DIR` without ownership/
    marker checks, and a non-root `--system` run can fail mid-upgrade (binaries replaced, web not).
22. `packaging/Dockerfile` defaults `--listen 0.0.0.0:8787`, and the documented `--network host`
    example exposes the control API on every host interface (auth remains required, but this
    violates the documented loopback-only contract).
23. `scripts/dev-env.sh` overwrites `~/.cargo/config.toml` when `cc` is missing, discarding
    unrelated configuration.

### Spec conflicts (human decision, no code change)
24. Channel-text repeats clone the same `(src, seq)` while `PROTOCOL.md` says seq increments for
    every transmitted frame; relays dedup repeats, so they cannot repair loss after a relay heard
    copy one.
25. `PROTOCOL.md` documents 32 resource retries in one place and 6 in another (implementation uses
    32 normally / 6 in companion mode).
26. `WEBSOCKET-API.md` mentions `--reset-identity`, which the bridge binary does not expose.

### Lower-severity items observed but not patched
Dedup TTL only prunes on tick/capacity pressure; full-cache eviction sorts by key not time;
`can_originate` not applied to resources; simulator `send_position` targets itself and its
`AttachmentRef` describes plaintext rather than the sealed blob; CLI airtime overflow/zero-duty
reporting; FFI correlation maps keyed by bare `msg_id`, unbounded correlation maps, `import_state`
skips identity/channel invariants, `set_config` lost-update race, profile/region pair validation;
Android read-status merge regression and USB leak; web demo→live state bleed, cross-client reset
leakage, microphone capture after cancel, commands dropped while reconnecting, missing persisted
contacts on fresh sync, explicit `/api/ws` base URLs breaking REST derivation, attachment object
URL growth, stale error on `message_update`, `resetClient` clearing unrelated origin storage, and
Nodes rows not keyboard-activatable.

---

## 3b. Follow-up fixes (second pass, after the initial report)

These were the next-highest-impact items from §3 and are also committed:

| Commit | Fix |
| --- | --- |
| `bridge: stop disabled gateway connectors from injecting or testing` | The connector-level `enabled` flag now gates inbound injection and `/test`, not just `inbound.enabled`. |
| `bridge: reject attachments larger than the active profile can transfer` | Payloads above `util::max_attachment_bytes` return `too_large` before any frame/row; uses fresh CSPRNG resource ids on direct, channel and retry paths. |
| `bridge: bound HTTP connections, request reads and pre-auth body sizes` | 256-connection semaphore, 30 s request deadline, complete-header cap, and Content-Length body caps applied before buffering (1 MiB JSON / 32 MiB attachments only). |
| `packaging: bind the Docker control API to loopback by default` | Image CMD and INSTALL example now use `127.0.0.1:8787`; publishing the API requires an explicit override. |
| `scripts: stop dev-env.sh from overwriting the global cargo config` | Zig linker shim goes to the gitignored repo-local `.cargo/config.toml`; an existing file is preserved. |
| `core: bound partial incoming resource state` | Partial incoming transfers expire after idle timeout and are capped at 64 resources / 4 MiB aggregate. |
| `bridge: release OBB handshake slots after the handshake` | Established sessions no longer occupy the 30 pending-handshake slots (regression fails without the fix). |
| `core: cap frames per stored envelope and stop cross-sender offer suppression` | Per-group frame cap (2048) prevents unbounded same-group injection; offers are no longer filtered by a global id map. |
| `scripts: make web-bundle install/uninstall deletion-safe` | Refuses root/relative/HOME/ancestor targets, marks bundles, stages+swaps with rollback, and only uninstalls owned safe dirs; offline regression wired into `check.sh`. |
| `bridge: persist config atomically and serialize config mutations` | Same-dir temp + fsync + rename (0600) for backbone/links/gateway config, mutation mutex across clone→persist→publish, and token rotation persists before publishing. |
| `core: rotate store offers across all retained envelopes` | Per-peer cursor so backlogs over 16 ids are eventually offered. |
| `bridge: bound the per-IP handshake rate-limit map` | Cap at 4096 entries with expired-window reclamation. |
| `bridge: force active-content attachments to download` | HTML/SVG/XHTML/unknown types get `Content-Disposition: attachment`; media stays inline. |
| `docs: reconcile protocol replay, retry and reset contracts` | Documents the channel-text replay exception, 32/6 retry caps, and the real factory-reset API (no `--reset-identity`). |
| `ci: audit dependencies, smoke-test the Docker image and sanitize firmware tests` | CI now runs `cargo-audit`, builds the runtime image and waits for its healthcheck, and runs the firmware host suite under ASan/UBSan; the installer-safety suite is in `check.sh`. |
| `docs: propose hardening ADRs and record the unreleased branch` | ADR 0014–0017 (seed at rest, composite storage keys, OBB/2 trust model, Android/firmware data safety) as proposed contracts for the remaining code work. |
| `bridge: encrypt the identity seed at rest` | Versioned XChaCha20-Poly1305 envelope with an operator key file (systemd credential/Docker secret), identity-preserving v1 migration, fail-closed on missing/wrong key or tampering. |
| `android: wrap channel invite URLs (PSK material) at rest` | Channel invite URLs (which embed the PSK) are Keystore-wrapped with an `enc:v1:` prefix; legacy plaintext rows are read and re-wrapped. The identity seed was already Keystore-wrapped (ADR correction). |
| `bridge: remove TCP head-of-line blocking and bound peers` | Fan-out copies senders under the lock and uses `try_send` outside it; peers capped at 64, socket writes bounded, halves stop on shutdown. |
| `bridge: share the MCP write budget and cap event streams` | Process-wide 30 writes/minute across all remote-MCP sessions (not resettable by a new session) plus an 8-stream SSE cap with RAII slots. |
| `bridge: cap raw serial SLIP reassembly buffer` | The 64 KiB cap now applies to the raw fallback decoder too; overflow drops the partial frame and resynchronises. |
| `bridge: cancel OBB sessions on idle or a stalled writer` | Bounded session writes, a stop signal shared by both halves, idle watchdog cancellation, and abort of a writer that will not finish. |

**Still open from §3 at v0.7.2** (deferred to a proposed ADR, a contract decision, or unwritten work):

- OBB server authentication and per-peer identity — OBB/2, [ADR 0016](docs/adr/0016-obb-2-trust-model.md)
  (proposed, deferred; the v0.7.2 fixes only stop downgrades and enforce node pins).
- Composite `(src, msg_id)` bridge storage and the msg_id-only API ambiguity policy —
  [ADR 0015](docs/adr/0015-composite-storage-keys.md) (proposed, deferred).
- The rest of the Android data-safety batch (sender-scoped cache keys, transport drops, reset race)
  and firmware durability/RNG/atomic storage — [ADR 0017](docs/adr/0017-android-firmware-data-safety.md)
  (proposed, deferred; Android channel-PSK wrapping and the bridge identity envelope landed in
  v0.7.2).
- Gateway HMAC timestamp/replay window (needs an explicit contract decision).
- Store-offer `(src, msg_ref)` wire tuples (the no-wire rotating cursor landed in v0.7.2).
- First direct message near the MTU can omit a required identity hint; the PROTOCOL §11 origination
  limit is applied to announces only; StoreWant replay is destructive before TX confirmation;
  firmware frame sequences are persisted only on a dirty store queue; firmware still treats an
  unreadable identity seed as first boot and its storage is not atomic; the firmware RNG falls back
  to a deterministic chain; silent sync truncation (~2000 messages, no cursor/truncated flag).

Resolved by the follow-up passes (previously in §3): active-content serving policy, installer
web-directory ownership checks, Docker API loopback default, `dev-env.sh` config clobbering,
disabled-gateway enforcement, oversize-attachment false success, unbounded HTTP buffering/tasks,
unbounded partial resource state, same-group store growth, cross-sender offer suppression,
store-offer starvation, backbone per-IP limiter growth, OBB pending-handshake exhaustion,
remote-MCP write-budget reset/SSE limits, raw-SLIP reassembly growth, OBB session stalls, and the
channel-replay/retry-count/`--reset-identity` documentation conflicts. Also resolved in v0.7.2:
identity seed encryption at rest (`d7cffdc`, ADR 0014), Android channel-PSK wrapping (`ea53b81`,
ADR 0017), and TCP head-of-line blocking with unbounded peers (`4c3b974`).

### 3c. v0.7.2 end-game fixes

These were the last three items and have no row in the §3b commit table (see §3 items 5–6):

* **Startup token leak** — `run_backbone` printed the full setup payload (connection string and the
  step commands, all embedding the OBB/1 bearer token) on every start. It is now printed only on the
  first run or with an explicit `backbone --print-setup`; routine restarts print a non-secret
  summary. `--print-setup` still prints and exits. The `join` URL display is `host:port` only and
  never includes the token (no user-visible change; a regression test was added).
* **Rotation cannot evict established peers / MCP `kick_peers` ignored** — the manager gained
  `rotate_token_with(kick_peers)`; REST `POST /api/backbone/token/rotate` and WS
  `backbone_rotate_token` accept an optional `{"kick_peers": bool}` (absent/empty/`{}` = `false`, a
  non-boolean is a `400` / `bad_request` error); `openmesh_rotate_backbone_token` forwards the flag
  and keeps its `confirm:true` gate. Rotation persists and publishes the new token first (old token
  invalid for new handshakes), then — only with `kick_peers` — collects peer ids under the lock and
  kicks each outside it through the existing per-peer path (outbound links stopped via `stop_link`,
  peer closed with "kicked", `backbone_peer` "left" broadcast) and logs the count without secrets.
  No new response field, no wire change.
* **Non-atomic installer files** — `scripts/install.sh` copies each installed file (both binaries
  and the installed docs) to `<name>.new-$$` in the destination directory, sets its mode, then
  renames it over the target; a stale staging file is pre-cleaned, failures remove the staging file
  and keep the old file, abort/signal cleanup removes in-flight staging, and the old file is never
  deleted first. `--dry-run` still only echoes commands; the web-bundle swap is unchanged.
  Regression cases were added to `scripts/test-install-safety.sh`.

---

## 4. Verification — final state

| Check | Command | Result |
| --- | --- | --- |
| Format | `cargo fmt --all -- --check` | **pass** |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | **pass** |
| Rust tests | `cargo test --workspace --all-targets` | **pass** — 427 tests across 22 suites, 0 failed |
| Golden vectors | `gen_vectors` into a temp-compared tree | **no drift** — 8 vector files byte-identical |
| Simulator | `cargo run -q -p openmesh-sim` | **6/6 scenarios**, 9 messages delivered |
| Firmware host | `firmware/ci/host_tests.sh` | **53 cases / 3,789 assertions / 0 failures**, all 7 vector files replayed |
| WASM builds | `cargo build -p openmesh-{image,voice}-wasm --release --target wasm32-unknown-unknown` | **pass** |
| Web typecheck | `pnpm --dir apps/web run typecheck` | **pass** |
| Web build | `pnpm --dir apps/web run build` | **pass** |
| Web tests | `pnpm --dir apps/web test -- --run` | **pass** — 35 files / 400 tests |
| Installer safety | `sh scripts/test-install-safety.sh` | **pass** — web-bundle ownership/swap and atomic binary-staging regressions |
| Docs | `python3 scripts/check_docs.py` | **pass** (12 required files) |
| Help corpus | `python3 scripts/check_help.py` | **pass** (18 topics) |
| OpenAPI | `python3 scripts/check_openapi.py` | **pass** (41 paths, 48 operations, 37 route literals) |
| Bridge real-serial | `cargo test -p openmesh-bridge --features real-serial --all-targets` | **pass** — 224 tests across 10 suites, 0 failed |
| Rust dependency audit | `cargo audit --ignore RUSTSEC-2026-0620` | **pass** — 4 allowed warnings (unmaintained `bincode`/`paste`/`basic-toml`, yanked `pin-project-lite`); the ignore is documented in `.github/workflows/ci.yml` (AVX-512-only, stable builds unaffected) |
| Web dependency audit | `pnpm audit --prod` | **no known vulnerabilities** |

### Verification gaps (explicitly not claimed)
- `cargo audit` was skipped at audit time; it now runs locally (cargo-audit 0.23.0) and in CI with the single documented `RUSTSEC-2026-0620` ignore.
- ASan/UBSan could not link with the installed Zig 0.17.1 (`__asan_*` unresolved): the C++
  regressions are proven by assertions/canaries and a 32-bit run, not by a sanitizer.
- No real radios/boards, no Android instrumentation/emulator run in the patched tree (Android JVM
  suite of 187 tests passed during the audit; the audit fixes did not modify Android sources — the
  later v0.7.2 Android changes are CI-verified by `android.yml`, not locally).
- No Docker image build/run, no live browser session, no public-network exposure test, no
  TLS listener test (the CLI now refuses TLS rather than pretending to support it).
- OBB hardening is source- and scripted-handshake-tested; no hostile-network/real VPS run.
- Some fixes are behavioral and were verified by unit/integration tests rather than hardware
  (duty-cycle gating, CBOR hardening, resource-id generation).

---

## 5. Suggested commit sequence (historical)

*The fixes below are committed on `main`; this list is kept only as the review-time commit plan and
does not describe the current working tree.*

```
core: reject empty resource manifests instead of panicking
core: bind ACKs to their message reference and original recipient
core: generate CSPRNG resource ids and validate duplicate manifests
core/ffi: derive fresh resource ids instead of deterministic restart sequences
image-wasm: free encoder output with its original allocation layout
voice-wasm: free encoder output with its original allocation layout
bridge: preserve an unreadable identity seed instead of rotating it
bridge: reject MIME values that could inject response headers
bridge: repair lost attachment payloads on identical re-upload
bridge: refuse retries of cancelled messages
bridge: reject OBB open-mode downgrade and enforce node pins
bridge/mcp: redact backbone tokens throughout setup output
cli: keep bridge tokens out of connection errors
cli: fail closed on https/wss instead of downgrading to plaintext
cli: wait for real attachment completion before reporting delivery
web: never send bridge tokens to static help endpoints
web: handle live channel-join channel snapshots safely
firmware: bound StoreOffer/StoreWant id arrays
firmware: reject overflowing CBOR lengths
firmware: enforce duty/battery gates on companion-app TX
```

*(Historical. The repository policy forbids agents from committing; the human owner reviewed the
diffs and committed them for the v0.7.2 release.)*
