# ADR 0016 — OBB/2 backbone trust model

* **Status:** **design accepted (2026-12-15); implemented and wired behind the opt-in `protocol`
  flag; default stays v1.** Owner accepted the architecture and the migration policy
  (`v2` opt-in now, `auto` for the migration window, `v1` default until an external crypto/protocol
  review completes). The implementation is not externally reviewed and MUST NOT be enabled by
  default; activation requires that review.
* **Date:** 2026-12-08 (deferred in v0.7.2, 2026-12-13; implementation note added 2026-12-15;
  live-wiring note added 2026-12-15)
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

## 4a. Implementation note (2026-12-15)

Behind the opt-in `protocol: "v1" | "v2" | "auto"` setting (default `v1`) there is now an OBB/2
module in `crates/openmesh-bridge/src/transport/backbone/obb2.rs`: version negotiation, mutual
Ed25519 identity proof over a transcript that binds both node ids, both nonces, both ephemeral
X25519 identities, capabilities, session id and protocol version; ephemeral X25519 + HKDF-SHA256
per-direction keys; XChaCha20-Poly1305 records with strict per-direction monotonic counters
(replay/reorder/truncation/tamper rejected); mandatory server pinning; token kept as bootstrap
authorization; downgrade refusal; bounded handshake sizes/timeouts. It reuses the core
`Identity`/`PublicIdentity`/`dm_key` primitives and adds no dependency and no OMP/1 wire/vector
change. The normative wire contract is `docs/architecture/BACKBONE.md` §3b.

**Live wiring (2026-12-15).** `Bridge::start` shares a narrow signing capability
(`BackboneSigner`, `transport/backbone/signing.rs`) with `BackboneManager` before `Engine::new`
takes its own identity copy. The capability exposes only the node id/public identity and detached
Ed25519 signatures — never the seed — and is not serializable or logged with key material. The
server accept loop now dispatches on the configured revision: `v1` keeps the byte-identical OBB/1
path, `v2` performs the OBB/2 handshake and runs sealed sessions, and `auto` decodes the first
hello once and serves either revision (v2 first-class, legacy OBB/1 for migration). Pin, allowlist,
token and peer-cap checks run in the handshake; established sessions use sealed readers/writers
for control and OMP frames, and tamper/replay/reorder/truncation/non-sealed input closes the
session. The link connector dials v2 for `v=2` (requiring token + `node=`) and implements the
bounded `auto` fallback described in BACKBONE.md §3b.1. `--protocol v1|v2|auto` is available on
`openmesh-bridge backbone`; the REST/connection-string surface already carried `protocol`/`v`.

The default remains `v1`; OBB/2 cannot become the default without the external review and owner
acceptance in §2.6. Tests: `tests/backbone_obb2.rs` (module duplex), `tests/backbone_obb2_live.rs`
(two in-process bridges over TCP, refusal matrix, `auto`, sealed-session tamper/replay, config
route) plus the unchanged OBB/1 `backbone`/`backbone_links` suites.

New bridge-only domain strings: `openmesh/v1/obb2/handshake`, `/token`, `/session`, `/c2s`,
`/s2c`, `/frame`. They follow the existing `openmesh/v1/...` convention but are not OMP/1 payload
domains; they need review together with the transcript/nonce construction before activation.

Open review items: the core `dm_key` helper does not expose an X25519 low-order/contributory
check; tokenless `open` mode is refused entirely for v2 (stricter than the "loopback/testing only"
wording in §2.4); there is no rekey/ratchet, revocation or separate backbone identity; records
are not padded (length/timing metadata remains).

## 5. Open questions for the human owner

1. Migration window policy: how long must `auto`/v1 remain supported after v1.0?
2. Do community/public backbones (strangers connecting) need a separate admission model
   (invite keys, revocation) beyond the token+allowlist? That is a product decision.
3. Is a future OMP/2 ratchet (forward secrecy across sessions) required for v1.0, or is
   per-session forward secrecy from ephemeral X25519 sufficient for the backbone scope?
