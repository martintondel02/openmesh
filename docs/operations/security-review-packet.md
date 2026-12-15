# External security review packet

**Status:** **prepared for an external reviewer; no external review has been completed.** This is
the hand-over index, not a report and not a claim that the code is secure.
**Applies to:** the v1.0.x tree (tag **v1.0.2** plus the accepted-but-unreleased ADR-0019 mirroring
slice on `main`).
**Owner:** repository owner (review commissioning, findings triage, default flips).
**Related:** [ADR 0016](../adr/0016-obb-2-trust-model.md) · [ADR 0014](../adr/0014-identity-seed-encryption-at-rest.md) ·
[ADR 0019](../adr/0019-openweb-mirroring.md) · [BACKBONE.md](../architecture/BACKBONE.md) ·
[threat model](../architecture/ARCHITECTURE.md#6-security-model) ·
[release runbook](release.md).

> **What is blocked.** Until a reviewer signs off, OpenMesh must not claim it is "audited",
> "externally reviewed", "production-ready" or that OBB/2 is safe to enable by default. The owner
> gates in [release.md §2](release.md#2-owner-only-gates-that-block-a-full-v10-release) remain open
> even if this review is booked.

## 1. Why this packet exists

OpenMesh combines four security boundaries that a normal CI run cannot validate:

1. a custom mesh protocol and crypto construction (OMP/1);
2. an authenticated-but-plaintext backbone transport (OBB/1) with an opt-in, newly implemented
   mutually authenticated/encrypted revision (OBB/2);
3. portable identity backup and at-rest seed encryption (OMBK1 / ADR-0014);
4. a new, unreviewed fetch-client/sanitizer boundary for OpenWeb mirroring (ADR-0019).

The goal is a focused review of those boundaries, not a general code audit. Findings are triaged
and fixed before the corresponding default or claim changes.

## 2. Scope

### In scope

| Area | What to review | Why it matters |
| --- | --- | --- |
| **OBB/2 handshake and record layer** | Transcript binding, signature domains, ephemeral X25519/HKDF, record framing and counters, replay/reorder/truncation, pinning, downgrade/`auto`, token bootstrap, bounded parsing and DoS limits. | Opt-in today, intended to become the recommended backbone transport; a flaw would expose backbone traffic or allow impersonation. |
| **OBB/1 baseline** | Token HMAC proof, allowlist semantics, plaintext leg, rate limits, logging redaction. | Still the default; its limitations must be stated accurately. |
| **OMBK1 identity backup** | Argon2id parameters, KDF/AEAD AAD, canonical CBOR, length/bounds checks, error taxonomy, passphrase handling/zeroization, restore atomicity, rate limiting, cross-version behaviour. | The backup is a portable copy of the root identity; a flaw is identity compromise. |
| **Identity seed at rest** | ADR-0014 envelope, HKDF key derivation, migration from plaintext v1, fail-closed behaviour, operator key-file handling, no rotation on error. | Protects the identity from stolen disks/backups. |
| **Mirroring fetch client + sanitizer** | HTTPS-only/allowlist, SSRF/DNS/redirect revalidation, no credentials/proxy/cookies, size/time/concurrency caps, HTML tokenizer/sanitizer, inert links, signed provenance, logging. | New attack surface that processes hostile internet content. |
| **Bridge API auth and activity log** | Bearer token handling, loopback binding, WebSocket query token, CORS/CSRF posture, rate limits, MCP HTTP scopes, gateway HMAC/replay, write attribution and redaction. | A local API with write access is control of the node; the activity log is an accountability surface. |
| **Update and release integrity** | Installer checksum verification, release asset construction, workflow permissions, version checker, signed-APK path and the absence/presence of signatures. | Users must be able to trust what they download. |

### Explicitly out of scope (or reviewed separately)

* Real-radio range, duty, power and media performance — that is the
  [field QA gate](field-qa.md), not a code review.
* Android UI/Compose, web React and firmware application logic, except where they touch a security
  boundary above.
* Third-party dependency audits beyond the recorded versions and CodeQL/dependency alerts; the
  owner can provide the current reports.
* Legal/regulatory compliance of region tables (a separate owner/legal question).
* Physical attacks on a powered device, root/admin on a live host, memory scraping while the bridge
  handles secrets, and traffic-analysis resistance. These are documented as out of scope in the
  threat models; say so in the report rather than treating them as findings.
* Source code copied from restricted licences (LXST/rsLXST); the licence boundary is documented in
  [NOTICE](../../NOTICE) and the research notes.

## 3. Artifacts to hand over

### Normative contracts and threat models

* [PROTOCOL.md](../architecture/PROTOCOL.md) — OMP/1 frames, crypto, resources, store-and-forward,
  constants, key storage.
* [ARCHITECTURE.md §6](../architecture/ARCHITECTURE.md#6-security-model) — security model, relay
  assumptions, out-of-scope threats.
* [BACKBONE.md §3b](../architecture/BACKBONE.md) — OBB/2 handshake, records, negotiation, activation
  gate.
* [ADR 0016](../adr/0016-obb-2-trust-model.md) — OBB/2 decisions, open review items.
* [identity-backup.md](../design/identity-backup.md) — OMBK1 bytes, CBOR header, KDF/AEAD, bounds, error
  taxonomy, threat model.
* [ADR 0014](../adr/0014-identity-seed-encryption-at-rest.md) — seed envelope and migration.
* [ADR 0019](../adr/0019-openweb-mirroring.md) and [pages-mirroring.md](../design/pages-mirroring.md) —
  mirroring threat model, fetch policy, sanitizer profile, provenance and activation gate.
* [WEBSOCKET-API.md](../architecture/WEBSOCKET-API.md) and [OpenAPI 3.1](../api/openapi.json) — API auth,
  routes and schemas.
* [AI-NATIVE.md](../architecture/AI-NATIVE.md) — MCP scopes, read-only mode, activity log.
* [ux-help-system.md](../design/ux-help-system.md) §6.1 — the five radio link states (security-relevant
  copy correctness).

### Code and tests

| Boundary | Primary code | Tests / evidence |
| --- | --- | --- |
| OMP/1 crypto/frames | `crates/openmesh-core/src/` (`wire.rs`, `crypto/`, `resources/`, `store/`) | `cargo test -p openmesh-core`; `protocol/vectors/*.json`; firmware host-vector replay. |
| OBB/2 | `crates/openmesh-bridge/src/transport/backbone/obb2.rs`, `signing.rs`, `wire.rs` | `crates/openmesh-bridge/tests/backbone_obb2.rs`, `backbone_obb2_live.rs`, `backbone.rs`, `backbone_links.rs`. |
| OMBK1 | `crates/openmesh-bridge/src/identity_backup.rs`, HTTP handlers in `src/http/mod.rs` | `crates/openmesh-bridge/tests/identity_backup.rs`; OpenAPI `IdentityBackup*`/`IdentityRestore*` schemas. |
| Seed at rest | `crates/openmesh-bridge/src/token.rs` (envelope and loader), startup path in `runtime.rs` | Unit/integration tests in the bridge crate; `docs/operations/identity-restore.md`. |
| Mirroring | `crates/openmesh-bridge/src/mirror/` (config, fetch client, sanitizer, publisher) — landing on `main` for the next release | Mirror fixtures under `content/pages/fixtures/mirror-*` and the mirror tests that land with the slice; `crates/openmesh-bridge/tests/pages.rs` for the page store. |
| API / auth / activity | `crates/openmesh-bridge/src/http/mod.rs`, `activity.rs`, `token.rs`, `mcp.rs`, `gateway.rs` | `tests/api.rs`, `tests/mcp_http.rs`, `tests/gateways.rs`, `tests/agent.rs`; `scripts/check_openapi.py`. |
| Release integrity | `scripts/install.sh`, `scripts/release.py`, `scripts/check_versions.py`, `.github/workflows/release.yml`, `docs/operations/release.md` | Installer safety tests (`scripts/test-install-safety.sh`), checksum files, release workflow. |

The reviewer gets a read-only checkout at a named commit. Do not use the owner's data directory,
real radios, production tokens or a public network for the mirroring tests: the fetch-client suite
is designed to run against a hermetic local HTTPS server.

### Reproduction commands

```bash
# Bridge security boundaries
cargo test -p openmesh-bridge --test backbone_obb2 --test backbone_obb2_live
cargo test -p openmesh-bridge --test identity_backup
cargo test -p openmesh-bridge --test api --test mcp_http --test gateways

# Protocol and vectors (read-only: tests replay the checked-in vectors)
cargo test -p openmesh-core
git diff --exit-code -- protocol/vectors  # must be a no-op; never regenerate to make a test pass

# Static checks
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

For the mirroring slice, use its own hermetic tests when they land. A live internet fetch is not
part of the default suite and must not be added just to demonstrate a result.

## 4. Reviewer checklist

### OBB/2 handshake and records

- [ ] Does the transcript bind both node ids, both nonces, both ephemeral keys, capabilities, the
      session id and the protocol version? Can any field be substituted/replayed?
- [ ] Are the domain strings (`openmesh/v1/obb2/handshake`, `/token`, `/session`, `/c2s`, `/s2c`,
      `/frame`) disjoint and applied consistently? Is there any cross-protocol reuse with OMP/1 or
      page signatures?
- [ ] Is the X25519 exchange checked for low-order/contributory behaviour? If not, is the residual
      risk stated and accepted?
- [ ] Are per-direction keys and counters separate? Can a nonce/counter be reused, skipped or
      wrapped? Are replay, reorder, truncation and tamper all rejected?
- [ ] Is server pinning mandatory, and is the token only bootstrap authorization (never proof of
      identity)?
- [ ] Do `v1`/`v2`/`auto` behave as documented, with no in-band downgrade after a v2 hello? Can an
      active attacker force `auto` to v1, and is that correctly labelled?
- [ ] Are handshake sizes, timeouts, concurrency and post-auth frame sizes bounded? Is a failed
      handshake cheap for the server?
- [ ] Is key material zeroized/never logged? Are error messages distinguishable in a way that
      helps an attacker beyond the documented taxonomy?

### OMBK1 and seed at rest

- [ ] Is the header fully authenticated as AAD, including salt, nonce, KDF parameters, node id and
      label? Can any header byte change without an authentication failure?
- [ ] Are Argon2id parameters bounded on import, and are export defaults appropriate? What happens
      with an absurd `m_cost`/`t_cost`/`p_cost`?
- [ ] Is canonical CBOR enforced on parse (re-encode equality), and are truncation/trailing bytes
      rejected before AEAD?
- [ ] Are passphrase and seed buffers zeroized? Are there residual copies in error paths, logs,
      panic messages or the web UI?
- [ ] Is restore atomic, fail-closed and rate-limited? Does a failed restore leave the old seed
      untouched? Is "restart required, not live rotation" always true?
- [ ] Does the at-rest envelope fail closed with a missing/wrong key or tampered bytes, without
      rotating the seed? Is the legacy plaintext fallback clearly warned and documented?
- [ ] Can a backup from a newer format be rejected without guessing? Are cross-version and
      wrong-node-id cases covered?

### Mirroring fetch client and sanitizer

- [ ] Is the scheme/port/host allowlist enforced before DNS and again after every redirect? Are
      userinfo, query strings and fragments rejected?
- [ ] Are DNS rebinding, private/RFC1918/metadata addresses, IPv6 forms and open redirects handled?
      Is the resolved address pinned for the connection and revalidated per redirect?
- [ ] Are credentials, cookies, client certificates, proxy environment variables and ambient
      headers impossible to send? Are response size (encoded and decoded), time and redirect count
      capped?
- [ ] Can any HTML/CSS/JS/SVG/form/iframe/event handler/`data:`/`blob:`/`javascript:` content reach
      a renderer or a log? Is the sanitizer output deterministic for the same input?
- [ ] Is truncation always signed and visibly labelled? Is the mandatory "Mirrored copy" callout
      present even for a v0.8 reader?
- [ ] Is provenance covered by the manifest signature, and is the mirror key distinct from the node
      identity and source key? Are mirror writes confirm-gated and audited without page text?
- [ ] Are quotas, pinning, takedown/clear semantics and SSRF/resource-abuse limits enforced
      fail-closed?
- [ ] Does the UI ever present a mirror as the source's official site, or make an external link
      clickable?

### API, agents and update path

- [ ] Is every route except `/api/health` and the HMAC inbound webhook authenticated? Are tokens
      compared in constant time and never logged?
- [ ] Is the API loopback by default, and is the unsafe non-loopback binding clearly warned?
- [ ] Are WebSocket query tokens, CORS and browser-origin assumptions safe for a local panel? Any
      CSRF path on a state-changing route?
- [ ] Are MCP scopes, read-only mode, confirm gates and rate limits enforced server-side (not only
      in the UI)? Can an agent attribute a write to someone else?
- [ ] Do gateway HMACs cover the body and prevent replay? Are secrets only env-var names, never
      stored/returned/logged?
- [ ] Does the activity log capture metadata only (no bodies, tokens, seeds, PSKs, page text)?
- [ ] Does the installer verify checksums before writing, refuse path traversal, and avoid
      overwriting identity/data? Are release workflow permissions and artifact inputs least-
      privilege? Is the APK signing path understandable and verifiable when the keystore exists?

## 5. Questions for the reviewer

Please answer explicitly in the report:

1. **OBB/2:** Is the handshake transcript and domain separation sound? Would you enable it by
   default after fixes, and what residual risks remain (no ratchet/rekey, no padding, token as
   bearer bootstrap)?
2. **OBB/1:** Is the documented threat model accurate, or does any UI/doc imply more protection
   than the plaintext TCP leg provides?
3. **OMBK1:** Are the KDF/AEAD choices and bounds acceptable for a portable identity backup? Is the
   error taxonomy leaking anything useful? Is the restore flow safe enough for non-expert users?
4. **At rest:** Does the envelope/migration fail closed in every path? Is a required key for new
   installs the right v1.0 policy, or should the legacy fallback remain?
5. **Mirroring:** Is the sanitizer/fetch boundary reviewable as specified? Which findings must block
   `enabled=true` in a release, and which can be follow-ups?
6. **API/agents:** Is the local-API trust model (loopback + bearer token + activity log) adequate
   for an operator tool, or are additional controls needed before remote MCP is recommended?
7. **Release:** Are checksums, workflow permissions and the unsigned-APK caveat communicated
   honestly enough for users to make a decision?
8. **Overall:** Which of the claims in [FEATURES.md](../FEATURES.md) and the README are **not**
   supported by the code/tests as written?

## 6. Claims blocked until sign-off

| Claim | Blocked until | Current honest wording |
| --- | --- | --- |
| "Externally audited" / "security reviewed" | This review completes and findings are triaged/fixed. | "Not externally audited; review packet prepared." |
| "OBB/2 is production-ready / on by default" | OBB/2 review and owner acceptance. | "Implemented behind opt-in `protocol: v2|auto`; default is `v1`." |
| "Forward secret" | OMP/2 ratchets ship and are reviewed. | "No cross-session forward secrecy." |
| "Mirroring is safe / enabled by default" | Sanitizer/fetch review; default stays `enabled=false`. | "Opt-in, off by default, text-only, labelled, external review pending." |
| "Signed release APK" | Owner keystore secrets configured and signature verified. | "Debug APK in releases; signed release is an owner gate." |
| "Recommended for real use" / "field-validated" | Dated [field QA report](field-qa.md) across the claimed scope. | "Engineering-complete; field QA pending." |
| "No known vulnerabilities" | Never claim this from a point-in-time review. | "No audit has been completed; report vulnerabilities via [SECURITY.md](../../SECURITY.md)." |

## 7. Review logistics and triage

* **Access:** read-only checkout + this packet + the v1.0.2 release artefacts and their SHA-256.
  Ask the owner for the exact commit and any current dependency/CodeQL reports.
* **Environment:** a scratch host; no real radios, no production data dirs, no public network for
  mirror tests. The default test suite is hermetic.
* **Deliverable:** a written report with severity (critical/high/medium/low/informational),
  affected component, reproduction, impact and a suggested fix. A retest after fixes is part of the
  engagement.
* **Triage:** the owner records each finding, the fix commit and the retest result; critical/high
  findings block the corresponding default or release claim. Do not publish exploit details before
  a fix is available; use the private channel in [SECURITY.md](../../SECURITY.md).
* **After sign-off:** update this packet, the [release runbook](release.md), [ROADMAP](../ROADMAP.md)
  and [FEATURES](../FEATURES.md) in the same change. Until then this document is a plan, not evidence.
