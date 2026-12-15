# Identity backup and restore (`OMBK1`, v1.0)

* **Status:** implemented for v1.0; **format and crypto not yet externally reviewed** (see §10).
* **Scope:** the bridge node identity only (the 32-byte seed behind Ed25519/X25519). It does not
  back up messages, contacts, channels, page caches or the API token.
* **Normative for:** `crates/openmesh-bridge/src/identity_backup.rs`,
  `POST /api/identity/backup`, `POST /api/identity/restore`, `docs/api/openapi.json`,
  `docs/architecture/WEBSOCKET-API.md`, the web Settings card and the help topic
  [`content/help/security.md`](../../content/help/security.md).
* **Related:** [ADR 0014](../adr/0014-identity-seed-encryption-at-rest.md) (seed encryption at
  rest), [ADR 0003](../adr/0003-static-ecdh-then-ratchet.md) (key agreement),
  [PROTOCOL.md](../architecture/PROTOCOL.md) (node id derivation).

This document is the contract. Code must not change the bytes, field order, bounds or error
classes below without updating this document, the OpenAPI spec, tests and a `PROTO_VERSION`-style
migration note.

## 1. Problem and decision

The identity seed is the root of the node: Ed25519 signing key, X25519 static key, node id and all
derived state. ADR 0014 protects it at rest on the bridge, but there was no portable, deliberate
export/restore path. Losing the device therefore meant losing the identity; copying `identity.key`
copied either a plaintext seed or an envelope bound to the host key.

v1.0 adds a **portable, passphrase-encrypted backup envelope** (`OMBK1`) and two authenticated,
confirm-gated REST routes plus a Settings UI:

* export seals the seed in memory and returns only the envelope;
* restore verifies the envelope, then writes the seed atomically to the identity key path;
* the **running engine keeps the old identity until the bridge restarts** — restore is never a
  live rotation and must not be described as one.

The passphrase is independent of `OPENMESH_IDENTITY_KEY_FILE`: a backup can be restored on a host
with a different at-rest key (or none), because the at-rest envelope is re-created by the normal
identity writer after the seed is recovered.

## 2. Threat model

**Protects against**

* a stolen disk, backup directory, container image or accidental copy of the data directory;
* someone who obtains the `.ombk` file but not the passphrase;
* silent corruption: any changed header byte, salt, nonce, node id, label or ciphertext is rejected;
* a backup from a newer format version: rejected explicitly instead of being guessed at;
* an operator accidentally restoring a backup onto the wrong bridge: the operation is explicit,
  confirm-gated, authenticated and rate-limited, and it reports the new node id and the restart
  requirement.

**Does not protect against**

* root/admin on the live host, malware running as the user, memory scraping or a compromised
  bridge process while it handles the seed or passphrase;
* a weak passphrase guessed offline (Argon2id raises the cost; it cannot fix a guessable phrase);
* traffic analysis from the plaintext header: `created_ms` and `node_id` are visible in the file;
* loss of the backup plus passphrase — there is no recovery service;
* forward secrecy: a recovered seed can decrypt captured static-DH direct messages (OMP/2 ratchets
  remain future work, see ADR 0003);
* copies that already exist: old `identity.key` files, disk snapshots and pre-restore backups are
  not erased by this feature.

## 3. Envelope bytes

All integers are big-endian. The offset column is exact.

| Offset | Length | Field |
| --- | --- | --- |
| 0 | 5 | magic `OMBK1` |
| 5 | 4 | `header_len` as `u32` |
| 9 | `header_len` | canonical-CBOR header (§4) |
| 9 + `header_len` | 48 | XChaCha20-Poly1305 ciphertext: 32-byte seed + 16-byte tag |

Bounds (constants in `identity_backup.rs`):

| Constant | Value | Meaning |
| --- | --- | --- |
| `MAX_HEADER_BYTES` | 1024 | header cap |
| `MAX_BACKUP_BYTES` | 1081 | `5 + 4 + 1024 + 48`; larger inputs are `TooLarge` |
| `SALT_LEN` / `NONCE_LEN` | 16 / 24 | exact lengths |
| `SEED_LEN` / `TAG_LEN` | 32 / 16 | recovered plaintext / AEAD tag |
| `MIN_PASSPHRASE_BYTES` | 8 | minimum UTF-8 byte length |
| `MAX_PASSPHRASE_BYTES` | 256 | maximum UTF-8 byte length |
| `MAX_LABEL_CHARS` | 64 | optional header label |

The envelope must have exactly `9 + header_len + 48` bytes. Truncation, trailing bytes, a wrong
magic and an out-of-bounds `header_len` are malformed, not authentication failures.

## 4. Header (canonical CBOR)

The header is one CBOR map, encoded with RFC 8949 deterministic rules: shortest-form integers,
byte strings for binary values, text strings for text, and map keys in length-first bytewise
order. `ciborium` writes struct fields in declaration order, so the Rust field order **is** the
wire order. On decode the bridge re-encodes the parsed struct and requires byte equality; a
reordered, duplicated or otherwise non-canonical map is rejected as malformed.

| Key (in wire order) | CBOR type | v1 rule |
| --- | --- | --- |
| `v` | unsigned integer | exactly `1`; anything else → `UnsupportedVersion` |
| `kdf` | text string | exactly `"argon2id"`; anything else → `UnsupportedKdf` |
| `salt` | byte string, 16 bytes | fresh random salt per export |
| `label` | text string, optional | omitted when absent; trimmed, ≤ 64 chars, no control characters |
| `nonce` | byte string, 24 bytes | fresh random XChaCha20 nonce per export; never reused |
| `m_cost` | unsigned integer | Argon2id memory cost in KiB, bounded below |
| `p_cost` | unsigned integer | Argon2id parallelism, bounded |
| `t_cost` | unsigned integer | Argon2id passes, bounded |
| `node_id` | text string, 16 lowercase hex | node id derived from the seed |
| `created_ms` | unsigned integer | export time, epoch milliseconds, informational only |

Accepted parameter bounds on import: `m_cost` 8192–262144 KiB, `t_cost` 1–10, `p_cost` 1–8.
Export always uses the OWASP defaults:

| Parameter | Default | Constant |
| --- | --- | --- |
| memory | 19 456 KiB (19 MiB) | `DEFAULT_M_COST_KIB` |
| iterations | 2 | `DEFAULT_T_COST` |
| parallelism | 1 | `DEFAULT_P_COST` |
| salt | 16 random bytes | `SALT_LEN` |
| nonce | 24 random bytes | `NONCE_LEN` |

`node_id` in the header is authenticated by the AEAD; after decryption the bridge re-derives the
node id from the seed and rejects a mismatch (`IdentityMismatch`). It is therefore impossible for a
valid backup to write a seed under a different node id.

## 5. Cryptography

1. `key = Argon2id(passphrase_utf8, salt, m_cost, t_cost, p_cost, output = 32 bytes)`, version
   `0x13`.
2. `ciphertext = XChaCha20-Poly1305(key, nonce, plaintext = seed, aad = header_aad)` where
   `header_aad = b"openmesh/v1/identity-backup" || header_bytes`.
3. The key buffer and plaintext are held in `zeroize` wrappers and wiped when the operation ends.
   The passphrase is copied into a zeroizing buffer for the call; see §8 for residual copies.

Because the whole header is associated data, changing the salt, nonce, KDF parameters, node id or
label causes authentication failure instead of a silently different identity. A wrong passphrase
and a tampered envelope are cryptographically indistinguishable and intentionally share the same
typed error (`AuthenticationFailed` → HTTP `409 wrong_passphrase_or_tampered`).

## 6. Error taxonomy

`BackupError` is typed; HTTP maps it as follows. Messages are fixed, beginner-friendly strings and
never include the seed, passphrase, backup bytes or raw parser output.

| Typed error | HTTP | `code` | When |
| --- | --- | --- | --- |
| `TooLarge` | 413 | `too_large` | body > 8 KiB, base64 > 4096 chars, or decoded envelope > 1081 bytes |
| `Malformed` | 400 | `invalid_backup` | bad magic/length/truncation/non-canonical header/non-base64 |
| `BadParams` | 400 | `invalid_backup` | KDF bounds, wrong salt/nonce length, bad label |
| `BadPassphrase` | 400 | `bad_passphrase` | fewer than 8 or more than 256 UTF-8 bytes |
| `UnsupportedVersion` | 409 | `unsupported_version` | header `v != 1` |
| `UnsupportedKdf` | 409 | `unsupported_kdf` | header `kdf != "argon2id"` |
| `AuthenticationFailed` | 409 | `wrong_passphrase_or_tampered` | AEAD tag failure (wrong passphrase or tampering) |
| `IdentityMismatch` | 409 | `identity_mismatch` | decrypted seed does not derive the authenticated node id |
| `RateLimited` | 429 | `rate_limited` | more than 8 attempts in a rolling minute; `Retry-After` header |
| `Crypto` | 500 | `internal` | platform crypto failure (never contains secrets) |

Missing `confirm: true` is `400 confirmation_required`; missing/invalid bearer token is `401
unauthorized`; a filesystem failure while writing the restored seed is `500 internal` and leaves
the previous identity file unchanged.

## 7. REST contract

Both routes require `Authorization: Bearer <token>`, are confirm-gated and body-bounded. The
machine-readable schemas live in [`docs/api/openapi.json`](../api/openapi.json); the human summary
is in [`WEBSOCKET-API.md` §5.3](../architecture/WEBSOCKET-API.md#54-identity-backup-and-restore-v10).

### `POST /api/identity/backup`

```json
{ "confirm": true, "passphrase": "…", "label": "phone backup" }
```

`label` is optional and non-secret. Success `200`:

```json
{
  "format": "OMBK1",
  "backup": "<base64 OMBK1 envelope>",
  "node_id": "68102c09d9c0aeca",
  "created_ms": 1767500000000,
  "kdf": { "name": "argon2id", "m_cost": 19456, "t_cost": 2, "p_cost": 1, "salt": "<base64 16 B>" }
}
```

The response carries `Cache-Control: no-store, max-age=0`, `Pragma: no-cache` and
`Referrer-Policy: no-referrer`. It never contains the seed.

### `POST /api/identity/restore`

```json
{ "confirm": true, "passphrase": "…", "backup": "<base64 OMBK1 envelope>" }
```

Success `202`:

```json
{ "ok": true, "node_id": "71b2c3d4e5f60718", "restart_required": true }
```

`node_id` is the identity that will be active **after** a restart. The bridge has written the seed
and has **not** changed the running engine, announced, broadcast `hello`, or touched the snapshot.
The previous seed file is replaced atomically; on any validation failure before the write, the old
file is untouched.

### Rate limiting and bounds

Each route allows 8 attempts per rolling 60-second window per bridge process. The limiter is
in-memory and resets on restart; it is defense-in-depth, not a global lockout. Request bodies above
8 KiB are rejected before JSON parsing; the decoded envelope is additionally bounded to 1081 bytes.
Both routes are only reachable on the local API socket (loopback by default).

## 8. Secret handling

* The seed is never returned by any API, never written to a URL, never rendered in the web UI's
  normal state and never stored in `localStorage`/`sessionStorage`.
* Activity log entries are metadata only: `export identity backup (OMBK1, Argon2id)` and
  `restore identity backup (written; restart required)`. Bodies, passphrases, backup strings and
  seed hex are not logged; error summaries use fixed messages.
* The bridge copies the seed into `zeroize::Zeroizing` buffers for export and restore and wipes the
  derived key and decrypted plaintext. The passphrase arrives as a JSON string in a bounded request
  body; the HTTP body buffer and the original JSON string are not zeroized by this version because
  the request is borrowed from the connection handler. Treat heap dumps and swap as in-scope for a
  compromised host (already excluded in §2).
* The web client keeps the passphrase only in component state for the duration of the request. It
  does not put it in the URL, the store, toasts, console output or analytics. Clearing the field
  after success/failure is intentional.

## 9. At-rest interaction and restart semantics

* Restore uses the same writer as normal startup (`token::write_seed`): same-directory temp file,
  fsync, rename, mode 0600, and the `OPENMESH_IDENTITY_KEY_FILE` envelope when configured. A host
  that encrypts its seed at rest keeps doing so after restore; the recovered seed is not written in
  plaintext on such a host.
* An encrypted-at-rest host needs its `OPENMESH_IDENTITY_KEY_FILE` readable during restore. If it
  is missing, the write fails closed and the old identity remains.
* The running bridge keeps the old identity in memory until restart. Backbone links, announces,
  contacts and QR codes therefore still refer to the old node id immediately after a successful
  restore. This is deliberate: silently rotating a live identity would invalidate contacts without
  a restart boundary.
* After restart, the engine announces the restored identity and all old contacts/QR codes for the
  previous identity are invalid.
* The REST route resolves the write target from the bridge data directory
  (`<data-dir>/identity.key`), which is the production layout created by `main.rs` and the CLI.
  Library embedders that override `BridgeOptions.identity_seed_path` with a non-standard path must
  not rely on this route's write target; the bridge daemon never does.

Operator procedure: [`docs/operations/identity-restore.md`](../operations/identity-restore.md).

## 10. Owner / external-review gates

This format is **implemented and tested, but not externally reviewed**. Before it is treated as a
v1.0 security guarantee, the owner/reviewer must still:

1. Commission or perform an independent review of the envelope bytes, canonical-CBOR rules, AAD
   construction, Argon2id parameters and the `zeroize` usage (including the residual HTTP body
   copies documented in §8).
2. Confirm the OWASP Argon2id baseline is still current and decide whether to calibrate
   `m_cost`/`t_cost` per release (mobile/low-end hosts may need a documented alternative).
3. Decide whether the plaintext header metadata (`created_ms`, `node_id`, optional label) is
   acceptable; it is authenticated but not confidential.
4. Review the UX wording and the passphrase-strength guidance with a beginner in the loop; the
   current minimum is 8 characters, which is a floor, not a recommendation.
5. Decide whether backups should be bound to an expiry/format epoch and whether a `v2` migration
   policy (and vector fixtures) is needed before v1.0 ships.
6. Review the per-process rate limiter and decide whether a persistent lockout/audit signal is
   required for high-value deployments.
7. Confirm the restore path on encrypted-at-rest hosts in an integration environment (the default
   test suite covers the writer/loader unit path but not a full env-key restore).
8. Keep this document, the OpenAPI spec, the help topic and the tests in sync if any of the above
   changes the contract.

## 11. Test coverage

Bridge unit tests (`identity_backup.rs`): roundtrip and parameter echo; OWASP defaults; wrong
passphrase == tampered ciphertext; header/salt/label/node-id tampering; magic/truncation; version
and KDF mismatch; non-canonical header; short salt; passphrase/label/size bounds; rate limiter.

Bridge integration tests (`tests/identity_backup.rs`): export shape/headers and no seed in the
response or activity log; restore writes 0600 and leaves the running identity/snapshot unchanged;
restart activates the restored node id; wrong passphrase, ciphertext and header tampering, and
version mismatch return 409; malformed/base64 and oversize return 400/413; auth/confirm/passphrase
gates; per-route rate limiting. Web tests cover request bodies, status/error mapping, download
bytes/filename, passphrase non-persistence and the card's warnings.
