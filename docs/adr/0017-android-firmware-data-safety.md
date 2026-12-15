# ADR 0017 — Android and firmware data safety, durability and RNG policy

* **Status:** proposed — firmware items implemented in the working tree, pending hardware QA and
  owner acceptance (v0.9.0 shipped the Android channel-PSK wrapping; the remaining Android items
  are still open). Scope: sender-scoped Android cache keys, log redaction, atomic attachment writes,
  fire-and-forget transport drops and the reset race, plus firmware durable sequence persistence,
  atomic storage and fail-closed RNG. The implemented part is CI-verified: the local dev host has
  no Android SDK/NDK (only a plain JDK), so Android lint/unit-tests/assembly were verified by the
  `android.yml` workflow, not locally; device QA remains a hardware gate.
* **Date:** 2026-12-08 (partially implemented in v0.7.2, 2026-12-13)
* **Decision record:** implementation contract for the Android app and the firmware storage/RNG
  layers; referenced from [COMPANION-API.md](../architecture/COMPANION-API.md),
  [PROTOCOL.md](../architecture/PROTOCOL.md) and the firmware README
* **Related:** [ADR 0005](0005-companion-radio-architecture.md) (companion radio boundary),
  [ADR 0014](0014-identity-seed-encryption-at-rest.md) (seed at rest)

## 1. Context

The post-v0.7.1 audit found data-safety issues that are local to the clients/embedded code and do
not need protocol changes:

**Android (`apps/android`)**
1. Message/media cache keys are derived from `msg_id` alone, so a second sender reusing an id can
   overwrite another conversation's cached content.
2. `MeshLog` calls include payload sizes and, in some paths, message bodies/PSK material; logcat
   is readable by adb and bug-report tooling.
3. Channel invite URLs (which embed the channel PSK as `psk=…`) are persisted verbatim in Room, so
   channel PSK material sits in plaintext at rest. (The identity seed itself is already wrapped
   with an Android Keystore key — see ADR 0014.)
4. Attachment writes are not atomic: a crash mid-write leaves a truncated file that later reads
   as valid.
5. Identity reset and engine start/stop race: concurrent reset/start can leave a half-reset state
   or start with the old seed.
6. Transport delivery uses `tryEmit`/drop semantics for some control events; a dropped event can
   hide a disconnect or an error from the UI.

**Firmware (`firmware/`)**
1. The outbound sequence counter is only persisted when the store is considered dirty, so a clean
   shutdown/reboot can reuse sequence numbers after power loss; reuse risks nonce/dedup issues.
2. RNG failures are not uniformly fail-closed; a weak/zeroed source must never silently produce an
   identity, keys or transmitted frames.
3. Store writes overwrite the live record before the new one is durable; power loss mid-write can
   corrupt the only copy.

## 2. Decision

### Android

1. **Sender-scoped cache keys.** All message/media cache and lookup keys become
   `(sender_node_id, msg_id)`; UI lookups use the same composite. No schema migration needed for
   in-memory caches; persisted rows gain a sender column via the existing Room/DataStore migration
   path.
2. **Logging policy.** `MeshLog` records metadata only: event, direction, sizes, durations, ids of
   the local peer. Message bodies, attachment bytes, PSKs, seeds and tokens are never logged; a
   redaction helper is used in error paths. Regression tests assert that representative paths do
   not contain body/PSK strings.
3. **Channel PSK material at rest.** Persist invite URLs wrapped with the existing
   Keystore-backed AES-GCM helper (`enc:v1:` prefix); unwrap on read, treat legacy plaintext
   rows as readable and re-wrap them on the next write. A failed unwrap is a user-visible error,
   never a silently dropped channel.
4. **Atomic attachment writes.** Write to `*.part`, fsync, rename over the final name; startup
   discards stale `.part` files; readers verify a stored length/checksum before use.
5. **Serialized lifecycle.** One mutex/state machine owns start, stop, reset and demo-mode
   switches; reset cancels engine jobs, stops the engine, wipes stores, rotates identity (or not)
   and restarts exactly once. A second reset during the first is rejected with a clear error.
6. **No silent event drops.** Control/error events use a bounded but reliably delivered channel
   (or are re-derived from state on reconnect); `tryEmit` is allowed only for coalescable telemetry
   where the UI re-reads authoritative state.

### Firmware

1. **Wear-leveled sequence persistence.** Two alternating reserved slots hold
   `{epoch, next_seq, crc32}`; each write goes to the older slot and is committed only after CRC and
   read-back verify. On boot the engine takes the maximum valid slot; if both slots are invalid it
   **refuses to transmit** (fail closed) and surfaces an error rather than reusing sequences.
   Factory reset explicitly resets the epoch, invalidating old sequences.
2. **Fail-closed RNG.** `hal::randomBytes` failures and obviously invalid output (all-zero/all-ones)
   abort identity generation, key generation and frame transmission with a visible error. There is
   no weaker fallback RNG in production builds.
3. **Atomic store records.** Replace the overwrite-in-place store format with
   `record header (magic, epoch, len, crc32) || payload`, written to an inactive slot/region and
   committed by the header last; readers ignore an incomplete/corrupt tail. The existing
   `StoreOffer`/`StoreWant` behavior and bounds are unchanged.
4. **Wear budget is measured, not assumed.** Any wear-leveling numbers in docs must come from a
   measured test or be labelled as an estimate (no fabricated figures).

## 3. Consequences

- Android needs no new dependency; migration touches the app's persistence layer and tests.
- Firmware changes touch storage/RNG hot paths and **require hardware QA** (flash wear, power-loss
  injection, real-board boot) before release; host tests cover logic only.
- Sequence persistence costs a small reserved flash region per board; the exact size is a board
  decision, documented in `firmware/README.md`.
- No wire-format change; golden vectors unaffected.

## 4. Validation plan

- Android: JVM unit tests for sender-scoped keys (two senders, same id), log redaction, atomic
  write recovery, reset/start serialization, and Keystore wrapper (shadowed on JVM where needed);
  instrumentation/device QA for Keystore and lifecycle remains a hardware gate.
- Firmware host tests: slot rotation/recovery, corrupt/partial slot fallback, both-invalid
  fail-closed path, RNG failure injection, atomic record recovery after simulated truncation.
- Hardware QA (human, radios required): power-loss during sequence/store writes, sustained wear
  estimate, boot after interrupted update.

## 5. Open questions for the human owner

1. Reserved flash size/wear budget per board — needs board support and measured numbers.
2. Should a both-slots-invalid board auto-recover by rotating identity (explicit user action) or
   stay bricked for TX until reflashed? Current proposal: fail closed + documented recovery.
3. Android: keep Room/DataStore or consolidate the message cache in one store as part of the
   sender-scoped change (implementation choice, no contract impact)?
