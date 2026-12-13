# ADR 0016 — OBB/2 backbone trust model

* **Status:** proposed — deferred (v0.7.2 shipped without it; design only, no implementation before
  external review). Scope: OBB/2 per-peer Ed25519/X25519 authenticated and encrypted sessions with
  native TLS, replacing the shared-token-plus-allowlist trust model of OBB/1.
* **Date:** 2026-12-08 (deferred in v0.7.2, 2026-12-13)
* **Decision record:** supersedes the trust section of [ADR 0009](0009-backbone-mode.md) for the
  OBB/2 transition; implementation contract for [BACKBONE.md](../architecture/BACKBONE.md)
* **Related:** [ADR 0003](0003-static-ecdh-then-ratchet.md) (static ECDH),
  [ADR 0001](0001-own-protocol-vs-reticulum.md) (own protocol),
  [ADR 0014](0014-identity-seed-encryption-at-rest.md) (identity at rest)

## 1. Context

OBB/1 (shipped in v0.2.0) is an authenticated **transport**, not an end-to-end encrypted one:

- Server side: a shared bearer token (or open mode) plus an optional node-id allowlist.
- A token holder can claim **any** node id in the allowlist; the token proves "member of this
  backbone", not "I am this node".
- Frames are written to the TCP socket in clear text. Backbone legs are documented as trusting
  the transport (VPN/SSH tunnel), but a compromised relay, a misconfigured listener on a shared
  host, or a curious VPS operator can read and inject.

The roadmap already schedules "OBB/2 TLS + identity" for v1.0 with external review. This ADR fixes
the design direction so the implementation is a reviewable increment rather than an ad-hoc patch.

## 2. Decision (recommended)

1. **Mutual cryptographic authentication in the handshake, using the OMP primitives already in
   the workspace** (Ed25519, X25519, HKDF-SHA256, XChaCha20-Poly1305) — **no new Rust dependency**.
   - Client proves possession of its node identity: sign the server challenge (transcript-bound,
     includes both node ids, session id and capabilities) with its Ed25519 key; the server
     verifies against the claimed node id and (if configured) the allowlist.
   - Server proves possession of its node identity the same way; clients **pin** the expected
     server node id (already supported for OBB/1 joins; becomes mandatory in OBB/2).
   - Ephemeral X25519 exchange + HKDF yields per-session send/receive keys; all frames and control
     messages are XChaCha20-Poly1305 sealed with a monotonic counter (nonce never reused; replay
     and reorder rejected).
2. **Explicit version negotiation.** Handshake advertises `obb/2`; a peer that only supports
   `obb/1` is refused unless the listener opts into `protocol: auto` during migration. A
   downgrade attempt (client offering v2, server answering v1) is rejected by v2 clients. The
   wire revision gets a `PROTO_VERSION`-style note in `BACKBONE.md` and a migration section.
3. **Configuration stays operator-first.** Backbone config gains `protocol: "v2" | "v1" | "auto"`
   (default `v1` until v1.0), and the setup/connection string carries the protocol. Existing
   v1 deployments keep working; operators see a warning that v1 is unauthenticated transport.
4. **No silent trust from the shared token.** The token remains a *bootstrap authorization*
   (who may attempt to join) but never substitutes for proof of node identity. `open` (no-token)
   mode is refused for v2 remote deployments (loopback/testing only).
5. **TLS 1.3 via `rustls` is considered and not chosen**, for now: it adds a server TLS stack plus
   certificate lifecycle to a component with no PKI story, while OMP already ships all needed
   primitives. Revisit if community relays need Web PKI interoperability.
6. **External review gate.** OBB/2 is implemented behind the opt-in flag, tested, and then frozen
   until an external crypto/protocol review signs off. Default flips to v2 only after that (v1.0).

## 3. Consequences

- Removes the "shared token holder impersonates an allowlisted node" and "plaintext backbone leg"
  risks; the bridge/backbone trust model becomes explicit and testable.
- More handshake bytes and CPU; backbone links are internet-scale, so this is acceptable.
- Interop break by design: OBB/2 peers cannot talk to OBB/1 unless the migration mode is used.
  Both sides of a community backbone must upgrade in a window; docs must plan that.
- Requires `BACKBONE.md` rewrite of the handshake/session sections, connection-string format
  extension, control-panel labels ("encrypted and authenticated" vs "legacy"), and tests.
- No new OMP/1 vectors (OBB has its own wire tests); no impact on radio traffic.

## 4. Validation plan

- Handshake tests: successful mutual auth; wrong key/signature; claimed-node spoof against the
  allowlist; missing token in v2; downgrade attempt; server node-id pin mismatch; replay of a
  previous handshake transcript.
- Session tests: sealed frames roundtrip; counter reuse/reorder rejected; truncated/tampered
  frame rejected; clean close and idle timeout still work (OBB/1 cancellation tests extended).
- Interop: v2↔v2 across two real in-process bridges (existing duplex test style), v2↔v1 refused,
  `auto` mode with one v1 peer during migration.
- Docs/help: `BACKBONE.md`, operations guide, setup payload/QR, control-panel copy; threat model.

## 5. Open questions for the human owner

1. Migration window policy: how long must `auto`/v1 remain supported after v1.0?
2. Do community/public backbones (strangers connecting) need a separate admission model
   (invite keys, revocation) beyond the token+allowlist? That is a product decision.
3. Is a future OMP/2 ratchet (forward secrecy across sessions) required for v1.0, or is
   per-session forward secrecy from ephemeral X25519 sufficient for the backbone scope?
