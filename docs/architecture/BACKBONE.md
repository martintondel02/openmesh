# OpenMesh Backbone Mode (OBB/1, opt-in OBB/2)

**Status:** OBB/1 normative for v0.2.0; multiple outbound links (§7b) normative for v0.7.0;
OBB/2 (§3b) **implemented and wired behind the opt-in `protocol: "v2"|"auto"` flag, not externally
reviewed and never enabled by default** (see §3b.8). Default stays `protocol: "v1"`; OBB/1 bytes
and the OMP/1 radio wire are unchanged.
**Applies to:** `crates/openmesh-bridge` (server + client), `apps/web` (control panel),
`tools/flash`/installers (deployment), `docs/INSTALL.md`
**Related:** [PROTOCOL.md](PROTOCOL.md) (OMP/1 frames), [WEBSOCKET-API.md](WEBSOCKET-API.md) §8
(bridge API), [../INSTALL.md](../INSTALL.md)

A **backbone** is an always-on OpenMesh bridge that accepts authenticated TCP links from other
bridges, gateways and repeaters. It is the "tower-free tower": one VPS/Raspberry Pi with a public
port joins distant meshes into one network, and its web panel shows live statistics and controls.

OMP frames stay end-to-end encrypted; the backbone only relays ciphertext and routing metadata.
The TCP link is therefore a *transport*, not a trust boundary for message contents. Transport
authentication (a shared token) prevents unauthorised peers from injecting traffic.

```
                       ┌───────────────────────────────┐
  radio mesh A ────────│  openmesh-bridge backbone     │
  (LoRa/UDP)           │   OBB/1 TCP :9443  + panel    │──────── radio mesh B
                       │   store-and-forward relay     │
                       └───────────────────────────────┘
                                   ▲  ▲
                    OBB/1 clients  │  │  (bridges, gateways,
                    with token     │  │   repeaters over IP)
```

---

## 1. Operating modes

| Mode | Command | Behaviour |
| --- | --- | --- |
| Backbone server | `openmesh-bridge backbone` | Listens on TCP, authenticates peers, relays frames between peers and its own radio/network interfaces, exposes `/api/backbone*`, serves the panel. |
| Backbone client | `openmesh-bridge join <openmesh://backbone?...>` | Dials a backbone, reconnects with backoff, advertises itself, relays frames between its local interfaces and the backbone. Shows up in the server's peer table. A bridge may run several links at once (§7b). |
| Legacy raw TCP | `--tcp-listen` / `--tcp-peer` | Pre-v0.2 length-prefixed frame stream, unauthenticated. Kept for compatibility, **not** exposed in the panel; use backbone mode for anything reachable from a network. |

A backbone server is a normal bridge in every other respect: it can own a LoRa radio, speak UDP on
the LAN, store messages for offline nodes (`store_forward`), and run the same WebSocket API for
local clients.

---

## 2. TCP framing

```
message := u16 BE length L (1..=4200) || payload[L]
payload[0] := kind
kind 0x00 : control message, payload[1..] = canonical CBOR (§3)
kind 0x01 : one complete OMP/1 frame, payload[1..] = frame bytes (≤ 240)
```

Unknown `kind` values are ignored (the length prefix keeps the stream in sync). A message with
`L == 0` or `L > 4200` is a protocol error and closes the connection. Each side MUST enforce
read/write timeouts and a maximum in-flight queue per peer.

---

## 3. Handshake

```
client                                    server
  │ ── HELLO ────────────────────────────▶ │   proto ovb/1, v 1, node_id, nonce, app, caps
  │ ◀────────────────────────── CHALLENGE ─ │   server node_id, server nonce, auth mode
  │ ── AUTH ─────────────────────────────▶ │   HMAC-SHA256 proof, or null for open mode
  │ ◀──────────────── WELCOME | AUTH_FAILED │   session, features, ping interval, max frame
  │ ── PING / PONG / STATS / frames ─────▶ │
```

Timeouts: 10 s per handshake step, 90 s without traffic closes the connection. The server MUST
rate-limit handshakes per remote IP (e.g. 10/minute, 30 concurrent pending) and MUST NOT log
tokens.

### 3.1 Control messages (CBOR maps, `kind 0x00`)

| `type` | Direction | Fields |
| --- | --- | --- |
| `hello` | C→S | `proto:"obb/1"`, `v:1`, `node_id:bytes(8)`, `app:str`, `nonce:bytes(16)`, `caps:u16` |
| `challenge` | S→C | `node_id:bytes(8)`, `nonce:bytes(16)`, `auth:"hmac-sha256"\|"open"`, `server:str` |
| `auth` | C→S | `mac: bytes(32)` or `mac: null` (open mode) |
| `welcome` | S→C | `session:u32`, `node_id:bytes(8)`, `name:str`, `features:[str]`, `ping_interval_s:u16`, `max_frame:u16`, `peers_connected:u16` |
| `auth_failed` | S→C | `reason:str` (`bad_token`, `not_allowlisted`, `max_peers`, `handshake_timeout`, `server_full`) |
| `ping` / `pong` | both | `nonce:u32` (`pong` MAY add `rtt_ms:u16` for the responder's view) |
| `stats` | both | `peers:u16`, `frames_in:u64`, `frames_out:u64`, `bytes_in:u64`, `bytes_out:u64`, `uptime_s:u64` |
| `close` | both | `reason:str` |
| `error` | both | `code:str`, `message:str` (then close) |

`features` in `welcome` currently: `["frames", "stats", "store_forward", "panel"]`.

### 3.2 Authentication

Default mode `token`:

```
token      : 32 random bytes, base64url (no padding), file mode 0600
mac        : HMAC-SHA256(key = token,
               "openmesh/backbone/v1/auth" || client_nonce(16) || server_nonce(16)
               || client_node_id(8) || server_node_id(8))
```

The server MUST compare the MAC in constant time. Tokens are never sent on the wire after the
initial `token`/rotation API response; a client only proves knowledge of them.

Mode `open` (explicit opt-in, `auth: "open"`) accepts `auth {mac: null}`. It exists for trusted
LANs and must be shown as a red warning in the panel and setup output.

Optional `allowlist`: when non-empty, only listed transport node ids may complete the handshake
(`auth_failed.not_allowlisted`). The transport node id is the peer's bridge identity, not
necessarily the source of every frame it relays.

---
---

## 3b. OBB/2 — mutually authenticated, encrypted sessions (opt-in, implemented, unreviewed)

**Status:** implemented and wired behind the `protocol` flag; **not externally reviewed** and
MUST NOT be enabled by default. The listener performs the OBB/2 handshake, enforces
pin/token/allowlist checks and runs sealed sessions when `protocol: "v2"`; the link connector dials
OBB/2 for `v=2`. `auto` follows the explicit policy in §3b.1. ADR 0016 is the design contract; this
section is the wire contract for the `obb2` module
(`crates/openmesh-bridge/src/transport/backbone/obb2.rs`) and its live wiring
(`server.rs`/`client.rs`).
OBB/2 replaces the OBB/1 "shared token + node id in `hello`" trust with proof of the Ed25519 node
identity on both sides, ephemeral X25519 key agreement and sealed records. The OMP/1 radio wire is
**unchanged** (§3b.7).

### 3b.1 Negotiation and refusal rules

The listener/connection setting is `protocol: "v1" | "v2" | "auto"` (default `"v1"`). The
connection string carries the requested revision as `v=1`, `v=2` or `v=auto`; an absent `v=` means
`v1`, and an explicitly unknown `v=` is rejected rather than silently downgraded.

| Listener | OBB/1 `hello` | OBB/2 `hello` |
| --- | --- | --- |
| `v1` | complete OBB/1 handshake (unchanged bytes) | refused (`auth_failed: server_full`, the OBB/1 rejection path) |
| `v2` | refused (`auth_failed: unsupported_version`) | OBB/2 handshake |
| `auto` | complete OBB/1 handshake | OBB/2 handshake |

* A v2 client that offers `obb/2` and receives an OBB/1 `challenge` MUST refuse the connection
  (`downgrade refused`). It MUST NOT send the OBB/1 HMAC or accept OBB/1 frames.
* `auto` is the migration mode only. An `auto` client may retry over OBB/1 **only** when the peer
  does not speak OBB/2 (`server_full`, `unsupported_version`, a clean EOF, or a v1 `challenge` in
  answer to a v2 hello, which is a downgrade attempt and counts as "no v2" for `auto` only). Pin
  mismatches, identity/signature failures, token failures and allowlist rejects are never retried
  over OBB/1.
* OBB/2 refuses tokenless `open` mode: a server without a token rejects with `auth_failed:
  bad_token`, and a client without a token does not connect at all.
* Server identity pinning is mandatory in v2: a client without `node=` (the expected server node
  id) refuses with `pin required`; a different server identity is rejected with `pin mismatch`.

**Implemented `auto` policy.** The migration mode is deliberately asymmetric and bounded:

* **Listener (`auto`):** decode the first OBB control message exactly once. An `obb/2` hello runs
  the OBB/2 handshake; anything that decodes as a legacy `hello` runs the unchanged OBB/1
  handshake. There is no in-band fallback after a v2 hello: a v2 peer that fails authentication is
  refused, never renegotiated as OBB/1. A `v2` listener refuses a legacy hello with
  `auth_failed: unsupported_version`; a `v1` listener refuses an `obb/2` hello through the
  unchanged OBB/1 rejection path (`auth_failed: server_full`).
* **Client (`v=auto`):** prefer OBB/2. It attempts OBB/2 only when the connection string carries
  both a token and `node=` (the mandatory pin); without them it uses OBB/1 directly and logs that
  OBB/2 cannot be attempted. If OBB/2 fails because the peer does not speak it
  (`unsupported_version`, `server_full`, a clean EOF, or a v1 challenge/downgrade answer), the
  client dials **once more** with a fresh TCP connection and completes OBB/1. Pin mismatches,
  identity/signature failures, token failures, allowlist rejects, timeouts and protocol errors are
  never retried over OBB/1.

### 3b.2 Handshake sequence

```
client                                                   server
  │ ── hello ─────────────────────────────────────────▶ │  proto "obb/2", v 2,
  │    identity(72), eph_identity(72), nonce(32),       │  versions [2], app, caps,
  │    node_id(8), app, caps, versions                  │  node id claimed
  │ ◀───────────────────────────────── obb2_challenge ─ │  server identity(72),
  │    identity(72), eph_identity(72), nonce(32),       │  ephemeral identity, nonce,
  │    auth "token", server, session, features,        │  session id, features,
  │    ping_interval_s, max_frame, peers_connected     │  limits
  │ ── obb2_proof ───────────────────────────────────▶ │  Ed25519 signature(64),
  │    signature(64), token_mac(32)                     │  bootstrap-token MAC
  │ ◀──────────────────────────────────── obb2_welcome │  server Ed25519
  │    signature(64)                                    │  signature(64)
  │ ══ sealed records, counter 0, 1, 2, … ═════════════▶ │
```

All handshake messages are OBB `kind 0x00` messages with canonical CBOR maps tagged `type`:
`hello`, `obb2_challenge`, `obb2_proof`, `obb2_welcome`, `auth_failed`. Sizes are bounded by the
existing OBB length prefix (`L <= 4200`); each step has a timeout (10 s by default). The
application string is capped at 200 bytes and a `challenge` advertises at most 16 features of at
most 64 bytes.

The identities are the 72-byte `node_id || ed25519_pk || x25519_pk` encoding from PROTOCOL.md. The
`eph_identity` field is an ephemeral `openmesh_core::Identity` used **only** as an X25519 key pair
for this handshake; it is freshly generated per connection and never persisted.

### 3b.3 Transcript and proofs

Both sides build the same transcript `T` (all integers big-endian, no CBOR ambiguity):

```
T = "openmesh/v1/obb2/handshake" ||
    u16(2) || client_node_id(8) || server_node_id(8) ||
    client_nonce(32) || server_nonce(32) ||
    client_eph_identity(72) || server_eph_identity(72) ||
    u16(len(app)) || app || u16(caps) || u32(session)
```

* `client_signature = Ed25519(client_identity, T || "/client")`
* `server_signature = Ed25519(server_identity, T || "/server" || client_signature)`
* `token_mac = HMAC-SHA256(token, "openmesh/v1/obb2/token" || SHA-256(T))`

The server verifies the claimed node id against the presented identity (the node id is
`SHA-256("openmesh/v1/node" || ed25519_pk || x25519_pk)[0..8]`), checks the allowlist (when
configured), checks the token MAC in constant time, then verifies the client signature. The client
checks that the server identity is self-consistent and equal to the pinned node id, then verifies
the server signature. Both signatures cover fresh nonces and ephemeral keys, so replaying a
previous handshake transcript fails. The role labels and the inclusion of `client_signature` in the
server-signed message prevent reflection.

New domain strings introduced by this section (they need ADR/spec review before activation):
`openmesh/v1/obb2/handshake`, `openmesh/v1/obb2/token`, `openmesh/v1/obb2/session`,
`openmesh/v1/obb2/c2s`, `openmesh/v1/obb2/s2c`, `openmesh/v1/obb2/frame`. They follow the existing
`openmesh/v1/...` convention but are bridge-only and unrelated to OMP/1 payload domains.

### 3b.4 Key derivation

```
dh      = X25519(client_ephemeral_dh, server_ephemeral_dh)
shared  = HKDF-SHA256(salt="openmesh/v1/dm", ikm=dh,
                      info=min(client_eph_node_id, server_eph_node_id) ||
                           max(client_eph_node_id, server_eph_node_id))
                      # ^ exactly `openmesh_core::Identity::dm_key` over the two ephemeral
                      #   identities, reused instead of a second key-agreement helper
context = SHA-256(T || client_signature || server_signature)
c2s_key = HKDF-SHA256(salt="openmesh/v1/obb2/session", ikm=shared,
                      info="openmesh/v1/obb2/c2s" || context)
s2c_key = HKDF-SHA256(salt="openmesh/v1/obb2/session", ikm=shared,
                      info="openmesh/v1/obb2/s2c" || context)
```

The client sends with `c2s_key` and receives with `s2c_key`; the server does the reverse. Keys are
per-session and per-direction, held in zeroizing wrappers, and dropped when the session ends.

### 3b.5 Record format, nonce and counter

```
record   := u16 BE L (1..=4200) || kind 0x02 (sealed) || counter u64 BE || ciphertext+tag
plaintext:= inner OBB message: kind 0x00 || control CBOR, or kind 0x01 || one OMP/1 frame
nonce    := 0x00000000 || counter u64 BE || 0x000000000000000000000000   (24 bytes)
aad      := "openmesh/v1/obb2/frame" || direction (0x01 c2s / 0x02 s2c) || counter u64 BE
aead     := XChaCha20-Poly1305(key_dir, nonce, aad, plaintext)
```

* Counters start at 0 in each direction and MUST increase by exactly one per record.
  `got < expected` is a replay, `got > expected` is a reorder/skip; both close the session.
* A record whose sealed payload is shorter than 8 + 16 bytes is a truncation; a failed AEAD tag is
  tamper. Both close the session; no error text is sent back.
* A non-sealed kind in a v2 session is a protocol error. Unknown *inner* message kinds are ignored
  as in OBB/1 (the length/counter keeps the stream in sync).
* The counter is a `u64`; exhausting it is a hard error (no nonce reuse). There is no rekey in this
  revision.
* Idle handling is the existing 90 s no-traffic close, and `close`/`error` control messages travel
  sealed like every other record.

### 3b.6 Configuration and migration window

Server configuration (`<data-dir>/backbone.json`, §5) gains `"protocol": "v1"` (default),
`"v2"` or `"auto"`. The control API exposes it in `GET /api/backbone`, `GET /api/backbone/setup`
and `POST /api/backbone/config`; an unknown value in the API is an error, while an unknown value
already persisted in the file falls back to `v1` (a typo must not invalidate the whole file). The
setup connection string carries `v=1|2|auto`.

Migration guidance:

1. Keep `v1` (default) for every existing deployment; nothing changes on the wire.
2. Upgrade both ends of a link before selecting `v2`. There is no in-band v2↔v1 fallback: a v2
   listener refuses v1 and a v2 client refuses a v1 answer.
3. During the window, `auto` accepts v1 and v2 listeners/clients. `auto` is not a security
   downgrade *by itself*, but an active attacker can force an `auto` client onto OBB/1; use it only
   for the upgrade window.
4. After every link is v2, drop `auto` and keep v1 listeners only as long as the operator's
   migration policy requires (open question in ADR 0016).
5. The token remains the bootstrap authorization in v2 (and is still required); rotate it as
   today. The allowlist still filters transport node ids; it is no longer the identity proof.

### 3b.7 Wire revision note (no OMP/1 change)

OBB/2 is a **backbone-only** wire revision. It does not change OMP/1 frames, the 22-byte header,
the AEAD AAD rules, `PROTO_VERSION`, golden vectors in `protocol/vectors/`, or firmware. A
backbone still relays ciphertext and routing metadata; the OBB/2 record envelope wraps the same
inner `kind 0x00` / `kind 0x01` messages. `docs/architecture/PROTOCOL.md` is unaffected. This is
the "PROTO_VERSION-style note" required by ADR 0016 §2: the revision lives here and in the
`obb/2` handshake, not in the radio protocol.

### 3b.8 Security limitations and activation gate

**This implementation is not externally reviewed. Do not enable it by default.** In addition:

* **Activation gate:** OBB/2 is implemented and wired behind the opt-in flag, but it is not
  externally reviewed and must not become the default. The shipped default remains `v1`. Enabling
  `v2` is an explicit operator decision; production use waits for external crypto/protocol review
  and owner acceptance (ADR 0016 §2.6). The bridge shares a narrow signing capability
  (`BackboneSigner`) with the backbone manager; it exposes node id/public identity/signature
  operations only, never the identity seed, and the seed is not logged or serialized.
* `auto` is a **migration** mode, not a security upgrade: an active attacker who can interfere
  with the first v2 attempt can force the bounded OBB/1 retry. Use it only during an upgrade
  window, then move both ends to `v2`.
* A `v1` listener and a `v2` listener are mutually incompatible by design; mixed-version
  backbones work only through `auto` on both sides during the window.
* No native TLS and no Web PKI/certificate interop: OBB/2 authenticates the two bridge node
  identities with OMP primitives. It does not claim TLS, X.509, ACME or "HTTPS for backbones".
* Per-session forward secrecy only (ephemeral X25519). There is no ratchet, rekey, revocation or
  identity rotation in this revision.
* The AEAD nonce is a counter; a bug that reuses a counter with the same key is catastrophic. The
  code rejects duplicates/reorders and fails closed on counter exhaustion, but this is exactly the
  kind of logic external review must check.
* The shared secret uses `openmesh_core::Identity::dm_key`; that helper does not expose an X25519
  "contributory" (low-order point) check. The transcript signatures bind the ephemeral keys to an
  authenticated identity, so an unauthenticated attacker cannot inject one, but a malicious
  authenticated peer's all-zero exchange is a review question.
* Metadata is unchanged: a backbone/observer still sees node ids, frame sizes, directions and
  timing. Records are not padded.
* Handshake messages are authenticated but not confidential (identities, nonces and ephemeral
  keys are visible); this is acceptable because node ids are already visible in relayed frames.
* The token is still a bearer bootstrap secret. OBB/2 stops a token holder from impersonating an
  allowlisted node, but a stolen token plus a stolen identity seed still allows impersonation.
* The `obb2` domain strings and the exact transcript/nonce construction need ADR/BACKBONE review
  and an external crypto/protocol review before the default flips to v2 (ADR 0016 §2.6).

---

## 4. Frame relay rules

After `welcome`, `kind 0x01` messages carry OMP frames:

1. A frame received from peer P is injected into the local engine (`Engine::ingest` with
   `LinkInfo { link: backbone(P), peer: P.node_id }`).
2. The engine emits `Outbound` frames. The bridge delivers each frame to:
   * every connected peer except the one it arrived from, and
   * every other local transport (LoRa / UDP / sim), honouring `SendMode::Direct(node)` by
     preferring the peer whose node id matches, otherwise flooding.
3. Relays respect OMP TTL/dedup exactly as on any other interface. The backbone MUST NOT rewrite
   frames or decrypt payloads.
4. Store-and-forward: with `store_forward: true` the backbone's engine keeps encrypted envelopes
   for absent unicast destinations and offers them when the addressee appears (see
   PROTOCOL.md §10). This is what makes it useful for a mesh whose nodes are only sometimes
   online.

---

## 5. Server configuration

Persisted at `<data-dir>/backbone.json` (mode 0600, created on first run):

```json
{
  "enabled": true,
  "bind": "0.0.0.0",
  "port": 9443,
  "auth": "token",
  "token": "<base64url 32 bytes>",
  "max_peers": 32,
  "allowlist": [],
  "store_forward": true,
  "name": "oslo-backbone",
  "public_host": "mesh.example.org",
  "ping_interval_s": 30,
  "stats_push_s": 30,
  "protocol": "v1"
}
```

* `public_host` is used to build the shareable connection string in the setup panel
  (falls back to the detected public/host address).
* Bind defaults to `0.0.0.0` **in backbone mode only** and prints a warning. The API (`:8787`)
  stays loopback-only unless explicitly changed.
* Listener settings (`bind`, `port`, `enabled`) apply live: the control API restarts the listener
  without dropping the process. Changing `auth`, `allowlist` or rotating the token takes effect
  immediately for **new handshakes**; peers that are already established keep their session.
  `POST /api/backbone/token/rotate` accepts an optional `{"kick_peers": true}` body which disconnects
  every established peer after the rotation, and `DELETE /api/backbone/peers/:node_id` (or the
  panel's per-peer kick) drops a single peer.
* `max_peers` rejects new handshakes with `max_peers` once reached.
* `protocol` selects the OBB wire revision (§3b): `"v1"` (default), `"v2"` or `"auto"`. Changing
  it affects **new** handshakes without restarting the listener: established sessions keep their
  revision, and the accept loop reads the policy per connection. A `v2` listener now starts and
  serves OBB/2; it refuses OBB/1 rather than silently falling back. `auto` serves both revisions
  under the §3b.1 policy. A `v=2` link requires both a token and `node=` (pin).
* Values are clamped/validated server-side (`port` 1..65535, `max_peers` 1..256, `name` ≤ 32
  chars, `public_host` ≤ 255 chars, allowlist entries 8-byte node ids, `protocol` one of the
  three literals).

---

## 6. Connection string

```
openmesh://backbone?host=<host>&port=<port>&token=<base64url>&node=<server_node_id>&name=<label>&v=1
```

* `v` is the requested OBB revision: `1` (default when absent), `2` or `auto` (§3b.1). An
  explicit unknown value is rejected. OBB/2 requires `node` (the pinned server node id).
* `token` is omitted in open mode (OBB/1 only; OBB/2 requires a token).
* Used by `openmesh-bridge join '<url>'` and shown (with copy + QR) in the panel.
* The token is a bearer secret: the panel hides it behind a reveal button and the setup
  instructions include rotation + firewall guidance.

---

## 7. Control surface

### 7.1 REST (all require the bridge token unless noted)

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/backbone` | `{enabled, running, bind, port, auth, protocol, token_set, max_peers, allowlist, store_forward, name, public_host, ping_interval_s, totals:{...}, links:[...]}` — token never returned; `links` is the §7b summary |
| GET | `/api/backbone/links` | `[{name, mode:"client", enabled, running, connected, connected_at_ms, attempts, last_error, url (token redacted), stats:{frames_in,frames_out,bytes_in,bytes_out}}]` |
| PUT | `/api/backbone/links/{name}` | Add/update one outbound link `{url, enabled?}`; persists `<data-dir>/backbone-links.json` (0600) and starts/stops its reconnect loop |
| DELETE | `/api/backbone/links/{name}` | Remove one outbound link and stop its reconnect loop |
| GET | `/api/backbone/peers` | `[{node_id, name, direction, remote_addr, connected_at_ms, last_seen_ms, frames_in, frames_out, bytes_in, bytes_out, rtt_ms, app_version, auth}]`; `auth` is `token`, `open`, or `obb/2` for a sealed OBB/2 session |
| POST | `/api/backbone/config` | Partial update of §5 fields (except token), including `protocol`; returns the new config + `restarted` flag |
| POST | `/api/backbone/token/rotate` | Returns `{token: "<new base64url>"}` **once**; the old token is invalid immediately for new handshakes. Optional body `{"kick_peers": true}` also disconnects every established peer after the rotation (default `false`) |
| DELETE | `/api/backbone/peers/:node_id` | Disconnect a peer (`{disconnected:true}`) |
| GET | `/api/backbone/setup` | Ready-to-copy onboarding payload, see §8 |
| GET | `/api/backbone/qr.svg` | QR code (SVG) of the current connection string, for terminal/print use |

### 7.2 WebSocket events / commands

Events (server → client, pushed while connected and on change):

```json
{ "v":1, "type":"backbone_status", "data": {
  "running": true, "peers": 2, "uptime_s": 3600,
  "frames_in": 1042, "frames_out": 998, "bytes_in": 250080, "bytes_out": 239520,
  "throughput_in_bps": 812, "throughput_out_bps": 764,
  "store_forward_envelopes": 3, "auth_failures": 0, "last_error": null,
  "links": [ { "name":"oslo", "mode":"client", "enabled":true, "running":true,
               "connected":true, "connected_at_ms":1760000000000, "attempts":1,
               "last_error":null, "url":"openmesh://backbone?host=…&token=redacted&…",
               "stats":{ "frames_in":100, "frames_out":90, "bytes_in":24000, "bytes_out":22000 } } ] } }

{ "v":1, "type":"backbone_peer", "data": {
  "action": "joined" | "left" | "updated", "peer": { ...same shape as GET /api/backbone/peers... } } }
```

Commands (client → server): `get_backbone`, `set_backbone_config`, `backbone_kick`
(`{node_id}`), `backbone_rotate_token` (optional `{kick_peers: true}`, default `false`). Unknown
fields are ignored, changes are broadcast back via `backbone_status` / `config`.

---

## 7b. Multiple outbound links (client side, v0.7.0)

A bridge may join **several backbones at once** — for redundancy, for bridging separate
communities, or as a failover pair. Each link is an independent OBB/1 client with its own token,
reconnect/backoff loop and statistics.

```
                    ┌──────────────────────┐
   radio mesh ──────│  openmesh-bridge     │
   (LoRa/UDP)       │   multiple links     │
                    └───────┬───────┬──────┘
                            │       │
                   OBB/1    │       │    OBB/1
                   token A  │       │    token B
                            ▼       ▼
                     ┌─────────┐  ┌─────────┐
                     │backbone │  │backbone │
                     │ oslo    │  │ cabin   │
                     └─────────┘  └─────────┘
```

### Configuration — `<data-dir>/backbone-links.json` (mode 0600)

```json
{"version":1,"links":[
  {"name":"oslo","url":"openmesh://backbone?host=mesh.example.org&port=9443&token=…&node=…","enabled":true},
  {"name":"cabin","url":"openmesh://backbone?host=10.0.0.5&port=9443&token=…&node=…","enabled":true}
]}
```

* Names are unique, 1–32 lowercase `[a-z0-9._-]` characters; the URL is a §6 connection string.
* `enabled:false` keeps a link in the file without dialing it (operator parking, maintenance).
* The file is created/updated by `PUT /api/backbone/links/{name}` and
  `openmesh-cli backbone links add`; it is never required — the legacy single-link path below
  keeps working.
* Unknown fields, duplicate names and invalid URLs are ignored at startup with a warning so a
  typo cannot take down the other links.

### Behaviour

* One reconnect loop per enabled link, each with exponential backoff + jitter (1 s → 30 s default),
  independent of the others: one unreachable backbone never affects another link.
* `GET /api/backbone/links`, `GET /api/backbone` (`links` field) and the `backbone_status`
  WebSocket event report per-link `connected`, `last_error`, `attempts` and frame/byte counters.
  Peer rows carry the link `name` so the panel can attribute sessions; `GET /api/backbone/peers`
  stays a flat peer list and may hold one row per backbone server.
* Tokens are redacted (`token=redacted`) everywhere in the API, CLI and logs. The only place a
  token is intentionally shown is the server-side `GET /api/backbone/setup` connection string
  (shown once on first run) and `POST /api/backbone/token/rotate`.
* Compatibility: an existing setup that runs `openmesh-bridge join <url>` (or the
  `POST /api/backbone/config {"join_url": …}` call) is imported/served as the link named
  `default`. A saved `backbone-links.json` takes precedence on startup; running `join` again
  updates the `default` entry. On restart every `enabled:true` link is restored.

### Loop safety and deduplication

A mesh may now reach the same frame over two paths (for example two backbones that peer with each
other, or a radio mesh that reaches both). This is safe: OMP/1 receivers deduplicate on
`(src, seq)` (`PROTOCOL.md` §4), so a duplicated frame is processed once, does not re-emit ACKs,
and is not relayed again by store-and-forward. The links are therefore **additive bandwidth, not
a loop hazard**. Two rules still matter:

1. **Do not create an intentional cycle of backbone servers.** Transient duplicates are cheap;
   an infinite relay loop is not. Backbone-to-backbone peering is deferred to OBB/2 (`remote-operations.md`
   §4); until then, connect each mesh bridge to backbones that do not re-share the same frames.
2. **Dedup state has limits.** The `(src, seq)` window is bounded; reconnect a link after a long
   partition and the engine will re-deliver recent frames rather than dropping them. That is
   correct (store-and-forward may replay), just do not tune TTLs to "fix" duplicates.

### Operator advice

* Use two links when the radios are the only path and the backbones are on different networks
  (different providers/VPS/houses) — not two links to the same host.
* Give each link a short, meaningful name (`oslo`, `cabin`, `field`) — it is what the panel,
  activity log and peer table show.
* Watch `last_error` per link: a permanently failing link is usually a rotated token or a firewall
  change, not something to retry forever.
* Rotate the token on the server, then update each link (`PUT /api/backbone/links/{name}` with the
  new URL) — links are independent, so you can rotate one backbone without touching the other.
* The API/CLI never print link tokens; copy the connection string from the backbone's setup page to
  the bridge that should join it.

---

## 8. Setup payload (`GET /api/backbone/setup`)

Everything the panel needs to onboard a user without reading docs:

```json
{
  "listen": "0.0.0.0:9443",
  "public_host": "mesh.example.org",
  "connection_string": "openmesh://backbone?host=...&port=9443&token=...&node=...",
  "token_set": true,
  "auth": "token",
  "steps": [
    { "title": "Install OpenMesh", "commands": ["curl -fsSL .../install.sh | sh"], "note": "..." },
    { "title": "Start the backbone", "commands": ["openmesh-bridge backbone --data-dir ~/.openmesh"], "note": "..." },
    { "title": "Open the firewall", "commands": ["sudo firewall-cmd --add-port=9443/tcp --permanent", "sudo firewall-cmd --reload"], "note": "..." },
    { "title": "Keep it running", "commands": ["openmesh-bridge install-service --backbone"], "note": "systemd user service, survives reboot" },
    { "title": "Connect a gateway", "commands": ["openmesh-bridge join '<connection-string>'"], "note": "..." }
  ],
  "systemd_unit": "[Unit]\n...",
  "firewall": { "firewalld": ["..."], "ufw": ["..."] },
  "exposure": {
    "recommended": "openflare",
    "provider": { "name": "Openflare", "url": "https://github.com/martintondel02/openflare",
                  "description": "Self-hosted tunnel, reverse proxy and control plane with outbound-only connectors and one public edge." },
    "when_to_use": "Your backbone is behind NAT/CGNAT, or you do not want to open an inbound port.",
    "steps": ["bind the backbone to 127.0.0.1", "create a TCP tunnel to 127.0.0.1:9443", "set public_host to the tunnel hostname", "share the connection string"],
    "alternatives": ["WireGuard", "Tailscale", "Cloudflare Tunnel", "Caddy/nginx stream TLS"],
    "bind_command": "openmesh-bridge backbone --bind 127.0.0.1 --port 9443 --public-host <host>",
    "guide_url": "https://github.com/martintondel02/openmesh/blob/main/docs/guides/backbone-exposure.md"
  },
  "notes": ["OpenMesh payloads are end-to-end encrypted; the backbone relays ciphertext only."],
  "panel_url": "http://127.0.0.1:8787/backbone"
}
```

Command strings are generated from the live configuration (port, public host, binary name).
The web panel renders these with copy buttons and a QR code; the CLI prints the same thing with
`--print-setup`.

---

## 9. CLI surface

```bash
# Server (first run generates a token, persists config, prints onboarding)
openmesh-bridge backbone [--bind 0.0.0.0] [--port 9443] [--data-dir DIR]
                         [--token-file FILE] [--token TOKEN] [--open]
                         [--max-peers N] [--allowlist ID,ID] [--name NAME]
                         [--protocol v1|v2|auto]      # v2 = unreviewed, opt-in, default off
                         [--public-host HOST] [--no-store-forward]
                         [--listen 127.0.0.1:8787] [--serve-web DIR] [--print-setup]

# Client (persistent outbound link to a backbone, reconnects with backoff)
openmesh-bridge join 'openmesh://backbone?host=...&port=9443&token=...'

# Service installation (writes a systemd user unit and prints the commands)
openmesh-bridge install-service --backbone [--system]

# Diagnostics through the local API
openmesh-cli backbone info
openmesh-cli backbone peers
openmesh-cli backbone kick <node_id>
openmesh-cli backbone rotate-token
openmesh-cli backbone connect '<url>'
openmesh-cli backbone disconnect <node_id>
# Multiple outbound links (v0.7.0)
openmesh-cli backbone links list
openmesh-cli backbone links add --url '<openmesh://backbone?...>' [--name oslo] [--disabled]
openmesh-cli backbone links remove oslo
```

`openmesh-cli` reads the bridge token from `~/.config/openmesh/bridge-token` (or `--token` /
`$OPENMESH_TOKEN`) and talks to `--api http://127.0.0.1:8787`.

---

## 9b. Public exposure (NAT, firewalls and Openflare)

A backbone is only useful to remote gateways if they can reach its OBB/1 port. Options, in order of
preference:

| Situation | Recommended |
| --- | --- |
| Gateways are on a VPN/WireGuard/Tailscale mesh | Keep the backbone bound to the VPN interface; no public exposure |
| Behind NAT/CGNAT, or you refuse to open an inbound port | **Openflare** (outbound-only connector + one public TCP edge) or another tunnel |
| You control the firewall and DNS | Port-forward 9443/tcp and terminate TLS in front (Caddy/nginx stream) |
| Temporary testing only | `ssh -L`/WireGuard from the gateway host |

`/api/backbone/setup` exposes an `exposure` object with the recommended provider, ready-to-copy
steps, alternatives, an optional copyable `bind_command` and a documentation `guide_url`, so the
panel and CLI can walk a user through it without external docs. `provider` is
`{name, url, description}`; `steps` and `alternatives` are arrays of strings. Clients MUST tolerate
the whole object being absent (older bridges) and fall back to local guidance.

**Openflare** (<https://github.com/martintondel02/openflare>) is a self-hosted tunnel, reverse proxy
and control plane with outbound-only connectors and one public edge: run a connector next to the
backbone, point a TCP service at `127.0.0.1:9443`, and give the backbone the resulting public
hostname via `--public-host` (or in the panel). It handles certificates and the public edge, so no
inbound port needs to be opened. The repository is being prepared for public launch; until it is
available, the WireGuard/Tailscale and Caddy/nginx recipes in
[`docs/guides/backbone-exposure.md`](../guides/backbone-exposure.md) work today.

Hard rules when exposing a backbone:

1. Expose **only the OBB/1 TCP port**. The bridge API/panel (`:8787`) stays loopback-only.
2. Keep `auth: token` (never `open`) and rotate the token if it ever leaked; allowlist known peer
   node ids when the set is small.
3. End-to-end encryption is unchanged by exposure: the tunnel operator sees ciphertext and
   metadata only, never message contents. The token is the transport access control.
4. If a tunnel terminates TLS at the edge, keep the token regardless — TLS is transport hygiene,
   not peer authentication.
5. Watch the panel's peer table and `auth_failures`; enable activity review and alerts for unknown
   peers.

## 10. Security model

| Concern | Mitigation |
| --- | --- |
| Unauthorised frame injection | HMAC-SHA256 token proof (constant-time compare), optional allowlist, max peers, handshake rate limits |
| Payload confidentiality | OMP frames are already E2E encrypted; the backbone stores/relays ciphertext only. It can see source/destination ids, sizes and timing. |
| Transport eavesdropping | For hostile networks terminate TLS in front of the port (Caddy/nginx/stunnel) or use WireGuard/Tailscale; documented in `docs/operations/backbone-deployment.md`. Native TLS may come in a later release. |
| Token leakage | Never logged, never returned by GET endpoints, hidden behind reveal in the panel; rotation invalidates the old token for new handshakes and `{"kick_peers": true}` (or a per-peer kick) drops established sessions; example config files use placeholders |
| DoS | per-IP handshake rate limit, 10 s handshake timeout, `max_peers`, per-peer queue cap, 90 s idle close, backpressure on slow peers |
| Privilege | backbone runs unprivileged, binds a high port, stores config 0600; systemd unit applies `NoNewPrivileges`, `ProtectSystem`, `PrivateTmp` |
| Replay | handshake nonces are fresh per connection; HMAC binds both nonces and both node ids. OBB/2 adds fresh ephemeral keys, signed transcript binding and strict per-direction record counters |
| OBB/2 confidentiality/authentication (opt-in) | §3b: mutual Ed25519 proof + ephemeral X25519/HKDF + XChaCha20-Poly1305 sealed records with monotonic counters; mandatory server pinning; wired into the listener/client behind `protocol: "v2"|"auto"`. **Not externally reviewed, never enabled by default, still gated on external review + owner acceptance.** |
| Web PKI / TLS interop | **Not provided.** OBB/2 uses OMP primitives and bridge node identities only; it is not TLS and does not interoperate with certificate-based peers. Terminate TLS in front of the port if that is an operational requirement. |

**What the operator can and cannot see:** metadata (which pseudonymous node ids exchange how many
bytes when), and the contents of traffic from nodes that trust the backbone operator's own
identity. Never message plaintext from other nodes.

---

## 11. Acceptance criteria (v0.2.0)

1. `openmesh-bridge backbone` starts, prints the onboarding guide, persists `backbone.json`
   (0600), serves the panel and `/api/health`.
2. Wrong token / allowlist miss / over-capacity are rejected with `auth_failed` + reason, counted
   in `auth_failures`, and never crash or leak the token.
3. `openmesh-bridge join <url>` connects, appears in `/api/backbone/peers`, relays an OMP frame
   end-to-end between two bridges over real TCP (integration test with two processes or two
   in-process bridges), reconnects after the server restarts.
4. Panel: stats cards, peer table with kick, live enable/disable + port change, token rotation
   (shown once), allowlist editor, store-forward toggle, setup wizard with copy buttons + QR;
   demo mode renders the panel with seeded peers and no backend.
5. `install.sh` installs a release binary + web bundle, verifies sha256, and `install-service`
   produces a working user systemd unit; docs cover Fedora/Debian/macOS/Windows and firewall.
6. All existing CI gates stay green plus new tests for handshake auth, peer accounting, control
   API, and panel components.
