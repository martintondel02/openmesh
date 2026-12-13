# ADR 0014 — Identity seed encryption at rest

* **Status:** **accepted (v0.7.2)** — bridge envelope shipped with the operator key file; Android
  was already Keystore-wrapped (no change needed); plaintext fallback is deprecated
* **Date:** 2026-12-08 · **Accepted:** 2026-12-13
* **Decision record:** MADR-style; implementation contract for
  [PROTOCOL.md §"Key storage"](../architecture/PROTOCOL.md), [ARCHITECTURE.md](../architecture/ARCHITECTURE.md)
  and the bridge/Android clients.
* **Related:** [ADR 0003](0003-static-ecdh-then-ratchet.md) (key agreement),
  [ADR 0007](0007-media-pipeline.md) (at-rest handling precedent),
  [ADR 0017](0017-android-firmware-data-safety.md) (Android/firmware durability)

## 1. Context

`PROTOCOL.md` requires devices to store the 32-byte identity seed encrypted at rest. Today:

| Component | Current state | Gap |
| --- | --- | --- |
| Firmware | `sealSeedAtRest` with an MCU-unique-id-derived key ([main.cpp](../../firmware/src/main.cpp)); documented as protection against casual flash extraction only | Compliant as scoped; threat model must be documented consistently |
| Bridge | plaintext hex in `identity.key` (mode 0600) | **Not compliant**: disk image, backup, container volume or accidental copy exposes the node identity |
| Android | already wrapped with an Android Keystore AES-GCM key (`IdentityStore`); only IV+ciphertext is persisted in DataStore | Compliant |

The seed is the root of the node identity (Ed25519 + X25519) and of all derived state. Rotating it
silently is worse than disclosing it, so any scheme must never replace an unreadable seed. The
existing dependency set already provides everything needed: `chacha20poly1305` (XChaCha20-Poly1305),
`hkdf`/`sha2`, `rand`, `zeroize`. **No new Rust dependency is required** for the bridge.

Threat model: protect seeds at rest against stolen disks/backups/images, accidental copies of data
directories, and other users on a shared host. It does **not** protect against root/admin on a live
host, a compromised process, or memory scraping; that is out of scope and must be stated in docs.

## 2. Decision

1. **Bridge envelope format v2 (`openmesh-identity-v2`).** A small binary envelope:
   `magic(8) || version(1) || scheme(1) || salt(16) || nonce(24) || ciphertext(32) || tag(16)` using
   XChaCha20-Poly1305 with AAD = the header bytes plus a fixed domain
   (`openmesh/v1/identity-envelope`). The seed never appears in a temporary plaintext file.
2. **Key sources, in order:**
   - `OPENMESH_IDENTITY_KEY_FILE` — a file containing 32 raw bytes or 64 hex characters, intended
     for systemd `LoadCredential=` / Docker secrets. Derive the envelope key with
     HKDF-SHA256(domain `openmesh/v1/identity-kek`).
   - Android: **no change needed** — `IdentityStore` already wraps the seed with a
     hardware-backed Android Keystore AES-GCM key using platform APIs only; the audit confirmed this
     is the intended scheme, and the remaining Android at-rest gap is channel PSK material in
     invite URLs (see [ADR 0017](0017-android-firmware-data-safety.md)).
   - No key configured: keep writing/reading the existing plaintext v1 file, but log a prominent
     startup warning. This fallback is **legacy and deprecated** and is planned to be off for new
     installs by v1.0 (see §6). Do **not** derive a "key" from `/etc/machine-id` or similar: that is
     obfuscation, breaks data-dir relocation, and would look like compliance without being it.
3. **Migration is automatic and identity-preserving.** On load: detect format; v1 + key → verify
   the seed, write the v2 envelope atomically (temp file 0600, fsync, rename), zeroize buffers;
   v1 + no key → leave as-is with the warning; v2 + missing/wrong key or tampering → refuse to
   start with a clear error. Never rotate, never fall back to a new seed.
4. **Factory reset** (`POST /api/admin/reset` with `new_identity: true`) replaces the envelope
   atomically; the old envelope is unlinked only after the new one is durable.
5. **No secrets in logs.** Seeds, keys, salts and nonces are never formatted; tests assert that
   startup/error paths do not contain the seed hex.
6. **Firmware** keeps its existing scheme; the key source (MCU unique id) and its limits are
   documented in `firmware/README.md` and cross-referenced from the protocol note. No format change.
7. **Android** keeps its existing Keystore wrapper; the wrapper is documented as the compliant
   scheme (no migration needed).

## 3. Consequences

- Operators who want encryption must provision one secret (systemd credential or Docker secret);
  installation docs and the systemd unit generator gain an opt-in key-file path.
- The data directory is no longer portable without its key when encryption is enabled; this is
  documented and is the intended property.
- No wire/API change. Golden vectors are unaffected (the seed is not wire data).
- Recovery: an operator who loses the key loses the identity; the reset API is the explicit,
  destructive path. Docs must say this in plain language.

## 4. Validation plan

- Envelope unit tests: roundtrip, tamper (ciphertext/tag/header/salt), truncation, wrong key.
- Loader tests: v1+key migrates exactly once; v1 without key stays plaintext with warning;
  v2 without key refuses; corrupted seed still never rotates (extends the existing regression).
- Integration: start bridge with key, restart, node id stable; assert the on-disk file no longer
  contains the seed hex; reset rotates atomically.
- Android: the existing JVM suite covers the Keystore-backed identity store; a device check
  remains a hardware QA gate.
- Docs: `PROTOCOL.md` key-storage section, `docs/INSTALL.md`, `docs/operations/`, firmware README,
  help topic for "Identity and recovery".

## 5. Open questions for the human owner

1. Should a key be **required** for new installs from v1.0 (breaking the no-key fallback)?
2. OS keyring support (desktop/bridge) would add a dependency (`keyring`/secret-service); accept
   later or not at all?
3. Key rotation story (identity rotation vs envelope key rotation) — envelope-key rotation is easy,
   identity rotation is destructive and already exposed via reset.

## 6. Resolution (v0.7.2)

Accepted with the release. The decision as implemented:

- **The bridge ships the v2 envelope.** With `OPENMESH_IDENTITY_KEY_FILE` pointing at a key file
  (32 raw bytes or 64 hex characters, e.g. a systemd `LoadCredential=` file or a Docker secret) the
  bridge seals the seed with XChaCha20-Poly1305 over an HKDF-SHA256 key, writes it atomically and
  migrates an existing plaintext v1 seed identity-preservingly. A v2 envelope with a missing/wrong
  key or tampered bytes fails closed (no rotation, no new seed).
- **Plaintext fallback is legacy and deprecated.** It remains implemented in v0.7.2 for existing
  installs without a key, but it is no longer the recommended mode: operators get a prominent
  warning, and a key is required for new installs by **v1.0** (open question 1 answered: yes).
- **Android needs no change** — the identity seed is already Keystore-wrapped; the outstanding
  Android at-rest item was channel-PSK material in invite URLs, which v0.7.2 wraps with an
  `enc:v1:` Keystore envelope (see [ADR 0017](0017-android-firmware-data-safety.md)).
- **Firmware keeps its existing scheme** (device-secret-derived sealing, documented as protection
  against casual flash extraction only); no format change.

Open questions 2 (OS keyring) and 3 (key rotation) remain open and out of scope for v0.7.2.
