# OpenMesh Bridge API — WebSocket + REST

**Status:** normative for v0.1.0
**Applies to:** `crates/openmesh-bridge` (server), `apps/web` (client), future mobile clients
**Base URL:** `http://127.0.0.1:8787` (default; configurable)

The bridge is a local daemon that owns the radio(s), the protocol engine and the message store.
Apps never talk to a radio directly on desktop; they talk to the bridge over loopback. This keeps
one implementation of storage/sync and lets multiple clients (web UI, CLI, future mobile) share
the same session.

---

## 1. Connection and auth

* WebSocket: `ws://127.0.0.1:8787/api/ws`
* REST: `http://127.0.0.1:8787/api/...`
* Auth: a random 32-byte token generated on first run and written to
  `~/.config/openmesh/bridge-token`. Clients send `Authorization: Bearer <token>` (REST) or
  `?token=<token>` (WebSocket, since browsers cannot set headers). Requests without a valid
  token MUST be rejected with HTTP 401 / WS close code 4401.
* `GET /api/health` is public (no token) and returns `{"ok":true,"version":"0.1.0"}`.
* The bridge MUST only bind loopback by default. Binding to `0.0.0.0` requires an explicit
  `--bind` flag and is documented as unsafe.

All JSON is UTF-8. Binary blobs (images, audio) are base64 inside JSON only for small payloads;
larger uploads use `POST /api/attachments` (raw bytes) and are referenced by id.

---

## 2. Envelope

Every WebSocket message (both directions) is a JSON object with:

```json
{ "v": 1, "type": "<type>", "id": "<optional client request id>", "data": { ... } }
```

* `v`: protocol version, currently `1`.
* Capability representation: `hello.node.caps` is a **u16 bitmask** (wire form);
  `node` events use a **string array** (`["gps","relay"]`) for readability. Clients must accept
  both forms wherever caps appear.
* `hello.node.public_key` is the bridge node's own 72-byte public identity (base64) or `null` if
  the bridge does not expose it. When null, clients cannot render their own contact QR and must
  degrade gracefully (v1 bridge behaviour).
* Own-identity reset is the confirmed factory reset (`POST /api/admin/reset`, §5.1) with
  `"new_identity": true`: the bridge wipes derived state, writes the new seed before returning and
  re-announces, so a restart cannot resurrect the old identity. There is no `--reset-identity`
  startup flag.
* `type`: discriminator (see tables).
* `id`: optional client-generated string; the server echoes it in the response for
  request/response commands. Server-pushed events omit it.
* `data`: type-specific object. May be absent for commands with no arguments.

Errors are always:

```json
{ "v": 1, "type": "error", "id": "<echoed request id>", "data": { "code": "bad_request", "message": "..." } }
```

Error codes: `bad_request`, `unauthorized`, `unknown_peer`, `not_found`, `too_large`,
`radio_busy`, `internal`. The page routes add `conflict` (manifest rollback or same-version
equivocation), `fetch_in_progress`, `too_many_requests`, `block_missing` and
`confirmation_required` (missing explicit confirm).

---

## 3. Server → client events

Events are pushed after the client sends `hello`-equivalent initial sync (see §4.1).

### 3.1 `hello`

Sent when the connection is accepted, and again after a confirmed factory-reset that rotates the
bridge identity (§5.1). Clients must refresh the cached node id/public key and re-render contacts
when a new `hello` arrives.

```json
{ "v":1, "type":"hello", "data": {
  "bridge_version": "0.1.0",
  "protocol": "omp/1",
  "node": { "node_id": "ab12…", "name": "martin-phone", "class": "client", "caps": 81,
            "public_key": null },
  "radios": [ { "id": "sim0", "kind": "sim", "label": "Simulator", "connected": true,
                "state": "virtual", "profile": "MEDIUM_FAST", "region": "EU868" } ],
  "features": ["images","voice","map","groups","store_forward","pages"],
  "store": { "messages": 0, "contacts": 0, "channels": 0 }
} }
```

Each `radios[]` entry carries a `state` string using the same values as `status.radio.state`
below; its `connected` flag is derived from that state (a `virtual` transport stays connected).

### 3.2 `status`

Periodic (1 Hz) bridge/radio status.

```json
{ "v":1, "type":"status", "data": {
  "uptime_s": 1234,
  "radio": { "connected": true, "state": "connected", "last_rx_ms": 1760000001234,
             "reconnect_attempts": 0, "tx_queue": 0, "airtime_used_pct": 0.4,
             "rssi": -87, "snr": 6.5, "frequency_mhz": 869.525, "tx_power_dbm": 14 },
  "mesh": { "tx_frames": 120, "rx_frames": 240, "forwarded": 31, "dropped": 4,
            "known_nodes": 12, "stored_envelopes": 3, "duty_cycle_pct": 0.4 },
  "storage": { "used_bytes": 1048576, "db_path": "~/.local/share/openmesh/openmesh.redb" }
} }
```

`radio.state` is the real link state of the bridge's radio transport:

| state | meaning |
| --- | --- |
| `connected` | The serial radio finished its companion handshake; frames can flow. |
| `connecting` | The bridge opened the serial port and is waiting for the radio handshake. |
| `reconnecting` | The link was lost (cable, power, radio reset) and the bridge is reopening it with backoff. |
| `disconnected` | The serial transport is stopped or no radio is attached. |
| `virtual` | No local radio: the simulator, UDP/TCP LAN or backbone transport carries frames (demo/sim behaviour). |

`radio.connected` is `true` for `connected` and `virtual` and `false` otherwise.
`radio.last_rx_ms` is the epoch-millisecond timestamp of the most recent frame received from the
radio (`null` until the first frame arrives), and `radio.reconnect_attempts` counts link losses
since the last successful attach (reset to 0 on attach). The same `state` string is exposed per
link in `hello.radios[]`.

### 3.3 `node`

Emitted when a node is discovered or its announce changes.

```json
{ "v":1, "type":"node", "data": {
  "node_id": "ab12…", "name": "solar-ridge", "class": "repeater", "caps": ["relay","store","gps"],
  "hops": 2, "last_seen_ms": 1760000000000, "rssi": -101, "snr": 4.25,
  "position": { "lat": 59.9137, "lon": 10.7522, "alt_m": 45, "accuracy_m": 8,
                "timestamp_ms": 1760000000000 },
  "battery_pct": 87, "is_contact": false, "public_key": "…base64 72-byte identity…"
} }
```

`caps` is an array of strings (`gps`, `wifi`, `ethernet`, `store`, `relay`, `ble`, `usb`,
`screen`, `audio_out`, `solar`) for readability.

### 3.4 `message`

A direct message, incoming or an echo of a locally-sent one (echoes carry `outgoing: true`).

```json
{ "v":1, "type":"message", "data": {
  "msg_id": 123456789,
  "src": "ab12…",                   // authenticated sender (same as `from`)
  "peer": "ab12…",                  // conversation partner (the other node)
  "from": "ab12…", "to": "cd34…",
  "kind": "text",                   // text | position | attachment | telemetry
  "text": "hello mesh",
  "sent_at_ms": 1760000000000,
  "received_at_ms": 1760000000050,
  "outgoing": false,
  "delivered": true,
  "read": false,
  "cancelled": false,
  "reply_to": null,
  "thread": null,
  "attachment": {
    "id": "att_7f3a",               // bridge attachment id (see §6)
    "mime": "image/jpeg", "size": 5120, "sha256": "…hex…",
    "duration_ms": null, "name": "trail.jpg", "progress": 1.0
  },
  "position": null
} }
```

* `attachment.progress` is 0..1 while a resource is transferring and 1.0 when complete.
  The bridge emits a `message_update` event with the same `msg_id` when progress changes.
* `cancelled` is `true` once the user cancelled an outgoing message/resource transfer. It is a
  terminal state: no further chunks or retransmissions are emitted for that message, and retry is
  refused. A cancelled message keeps its id (ids are never reissued).
* `src` is the authenticated sender node id (identical to `from`). Message ids are per-sender:
  two peers may legitimately use the same `msg_id` (ADR-0015). Use `src` + `msg_id` as the
  client-side identity and pass `src` to id-addressed commands when the id is not unique.
* `message_update` carries **only changed fields plus `msg_id` and `src`**; clients merge it into the
  existing message. A failed send stays failed until a `delivered`/`read` ack arrives or the
  client retries; a cancel emits `message_update` with `cancelled: true` (and `delivered: false`).
  A local delete emits `message_update` with `deleted: true` **and** `src`, so the deleted row is
  unambiguous when two senders share an id.
* Channel read state (`mark_group_read`) is client-side only in v1: there is no per-member read
  receipt for groups, because group frames are broadcast and ack-free.

### 3.5 `message_update`

Same shape as `message`; only changed fields are present plus `msg_id` and `src`.

### 3.6 `group_message`

```json
{ "v":1, "type":"group_message", "data": {
  "msg_id": 123456790, "src": "ab12…", "channel_id": "ff00…", "channel_name": "family",
  "from": "ab12…", "from_name": "martin", "sender_key": "…base64…",
  "kind": "text", "text": "on my way", "sent_at_ms": 1760000000000,
  "outgoing": false, "cancelled": false, "signature_valid": true,
  "attachment": null, "position": null
} }
```

### 3.7 `ack`

```json
{ "v":1, "type":"ack", "data": { "msg_id": 123456789, "peer": "ab12…",
  "kind": "delivered", "at_ms": 1760000001234 } }
```

### 3.8 `position`

```json
{ "v":1, "type":"position", "data": { "node_id": "ab12…", "channel_id": null,
  "position": { "lat": 59.9137, "lon": 10.7522, "alt_m": 45, "accuracy_m": 8,
                "speed_cm_s": 120, "heading_deg": 180, "timestamp_ms": 1760000000000 } } }
```

### 3.9 `telemetry`

```json
{ "v":1, "type":"telemetry", "data": { "node_id": "ab12…", "battery_mv": 3980,
  "battery_pct": 82, "uptime_s": 86400, "airtime_used_ms": 42000, "temperatur_c": 21,
  "solar_mv": 5100, "timestamp_ms": 1760000000000 } }
```

### 3.10 `store_offer`

```json
{ "v":1, "type":"store_offer", "data": { "relay": "ab12…", "count": 3 } }
```

### 3.11 `resource_progress`

```json
{ "v":1, "type":"resource_progress", "data": { "peer": "ab12…", "msg_id": 123456789,
  "res_id": 42, "received": 12, "total": 29, "direction": "in" } }
```

### 3.12 `backbone_status` and `backbone_peer`

Backbone-mode events are specified in [BACKBONE.md](BACKBONE.md) §7.2 and are only emitted when
the bridge runs with a backbone interface (or has an outbound backbone link). Clients MUST ignore
them when the `hello` payload does not list `"backbone"` in `features`.

### 3.13 `config`

Full configuration snapshot (reply to `get_config` and pushed after `set_config`).

```json
{ "v":1, "type":"config", "data": {
  "node": { "name": "martin-phone", "class": "client", "announce_interval_s": 1800 },
  "radio": { "profile": "MEDIUM_FAST", "region": "EU868", "tx_power_dbm": 14,
             "frequency_mhz": 869.525, "interface": "sim" },
  "features": { "auto_announce": true, "store_forward": true, "position_sharing": true },
  "channels": [ { "channel_id": "ff00…", "name": "family", "psk_set": true, "public": false } ]
} }
```

PSKs are never returned; only whether one is set.

### 3.14 `channels`

Full channel list. Sent in reply to `get_channels`/`sync`, after `create_channel`/`join_channel`, and
after a confirmed factory reset. `public: true` marks the built-in **Public Mesh** channel (no
privacy; anyone with the app can read/write; do not offer leave/delete).

```json
{ "v":1, "type":"channels", "data": {
  "channels": [
    { "channel_id":"a16d63142854cef4", "name":"Public Mesh", "psk_set":true, "public":true },
    { "channel_id":"11223344aabbccdd", "name":"family", "psk_set":true, "public":false }
  ]
} }
```

### 3.15 `page_site`

Emitted when a signed OMPage site version is stored or updated (`POST /api/pages/publish`, an
applied page delta from `POST /api/pages/delta` or a page-MIME resource, or a block arriving for a
cached site). Data is manifest metadata only — **never page text**:

```json
{ "v":1, "type":"page_site", "data": {
  "site": "9f49439e…", "version": 7, "index": "index",
  "body_hash": "d5a94ec4…", "updated_ms": 1767225600000, "channel": null,
  "pages": [ { "path":"index", "title":"Trail notes",
               "block":"1a5533e8…", "size":314,
               "mime":"application/openmesh-page+cbor",
               "diagnostics":{"unsupported_blocks":0,"blocked_links":[]} } ],
  "assets": [], "envelope_size": 567, "bytes": 1794,
  "private": false, "pinned": true, "last_used_ms": 1767225600000,
  "stored_at_ms": 1767225600000, "source": "publish"
} }
```

`private:true` sites are session-only unless `pages.cache_private` is enabled. `pinned:true`
marks a locally published/author site. Reader diagnostics (`unsupported_blocks`, `blocked_links`,
`parse_error`) never fail a page. `source` is `"publish"` for authored bundles and `"mirror"` for
the opt-in OpenWeb mirror; the signed manifest's optional `mirror` map remains the authoritative
provenance (the first page block is the mandatory "Mirrored copy" callout). There is no separate
mirror WS event: clients compare the mirror site key from `GET /api/pages/mirror` with the
`page_site` site key and read `GET /api/pages/mirror/state` for check/stale/takedown metadata.

### 3.16 `page_fetch_progress`

Flow-C pull progress (pages.md §6.3): emitted by the bridge acting as a client after an explicit
`?fetch=1&peer=<node-id>` request. `stage` is `requested`, `verified`, `failed` or `timeout`;
`error` is a stable code (`no_answer`, `not_found`, `bad_request`, `too_large`, …), never page
content. The response resource id is chosen by the serving peer, so progress is per
manifest/block, not per 180-byte chunk.

```json
{ "v":1, "type":"page_fetch_progress", "data": {
  "site": "9f49439e…", "peer": "a16d6314…", "stage": "requested",
  "block": "1a5533e8…", "path": "index", "version": 7,
  "bytes": null, "error": null
} }
```

Flow-C requests are `MessageKind::Control` app messages (`"OM/page/1 root <site>"` /
`"OM/page/1 block <block>"`), not a new frame type. The bridge never shows `control` text as a
chat message; serving is rate-limited to 1 request/s and 60 requests/min per sender, answers only
blocks it already has, and is on for public/served sites and off for private sites. Clients time
out after 20 s.

### 3.17 `page_cache`

Page-store accounting after any cache mutation (publish, delta apply, resource ingest, LRU
eviction, clear).
Same shape as `GET /api/pages/cache`; metadata only.

```json
{ "v":1, "type":"page_cache", "data": {
  "bytes": 1794, "manifest_bytes": 567, "sites": 1, "blocks": 5,
  "max_bytes": 67108864, "per_site_bytes": 1048576, "max_sites": 1024,
  "cache_private": false, "evictions": 0, "evicted_bytes": 0,
  "recent_evictions": [],
  "session_private": { "sites": 0, "blocks": 0, "bytes": 0 }
} }
```

### 3.18 `page_catalog`

Emitted when a validated `application/openmesh-page-catalog+cbor` attachment resource is
accepted on the built-in Public Mesh channel (`docs/design/pages-catalog.md` §6/§10.1). A catalog
is a list of **unverified hints**, never authority: direct-message and private-channel catalogs are
rejected and emit nothing, and a document whose canonical id was already processed is dropped
without a second event. `entries` uses the same hint shape as `GET /api/pages/catalog` (optional
`expires_ms`, `channel` and `description` appear only when present; `source` is `announce` for a
Public Mesh catalog and `manual` for the bridge's own confirmed announce):

```json
{ "v":1, "type":"page_catalog", "data": {
  "id": "4b577ad6fa3aed883e7a75337d7c68f746ce4f0eabdf5456d2ddcb15a916035d",
  "received_ms": 1767500000000,
  "entries": [
    { "site_key": "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
      "version": 7, "title": "Trail notes (TEST catalog hint)", "pages": 5, "bytes": 1794,
      "updated_ms": 1767225600000, "source": "announce",
      "first_seen_ms": 1767500000000, "last_seen_ms": 1767500000000, "fresh": true }
  ]
} }
```

The event never carries page content, source-node ids or internal document bookkeeping, and it
never triggers a fetch: opening a hint is the explicit `om://` flow that verifies the signed
manifest. `fresh` is a display filter over the author-asserted `updated_ms` and optional
`expires_ms`, not a security property.

---

## 4. Client → server commands

### 4.1 Initial sync

```json
{ "v":1, "type":"sync", "id":"s1", "data": { "since_ms": 0 } }
```

The server replies with a sequence of `node`, `message`, `group_message`, `config` events, then

```json
{ "v":1, "type":"sync_done", "id":"s1", "data": { "messages": 120, "nodes": 14 } }
```

### 4.2 Messages

| type | data | effect |
| --- | --- | --- |
| `send_message` | `{ "to": "<node_id>", "text": "...", "reply_to": null, "attachment_id": null }` | Encrypt and send. Returns `{"msg_id": n}` via `send_result`. |
| `send_group_message` | `{ "channel_id": "...", "text": "...", "attachment_id": null }` | Channel message. |
| `send_position` | `{ "to": "<node_id>" }` or `{ "channel_id": "..." }` | Uses the bridge's configured position (or `{"position": {...}}` to override once). |
| `mark_read` | `{ "msg_id": n, "src": "<node_id>"? }` | Sends a `read` ack when possible. |
| `retry` | `{ "msg_id": n, "src": "<node_id>"? }` | Re-send an unacked message. |
| `cancel_message` | `{ "msg_id": n, "src": "<node_id>"? }` | Cancel an outgoing message/in-flight resource transfer; stops chunks and retransmissions immediately, persists `cancelled: true`, emits `message_update` and replies `cancel_result` with `{ok, cancelled, msg_id}` (idempotent: `already_cancelled: true` once cancelled). No cancellation frame is sent on air. |
| `delete_message` | `{ "msg_id": n, "src": "<node_id>"? }` | Local-only delete; the `message_update` carries `src` and `deleted: true`. |

Message ids are per-sender (ADR-0015). These four commands accept an optional `src` sender node
id. Without it, exactly one matching stored message behaves as before; if more than one sender
uses the id the bridge answers `error` with `code: "ambiguous_msg_id"` and
`data.candidates: ["<node_id>", …]` and changes nothing. It never picks a candidate arbitrarily.
`src` must be 16 hex characters (`400` otherwise).

`send_*` commands get a response:

```json
{ "v":1, "type":"send_result", "id":"m1", "data": { "msg_id": 123456789,
  "est_airtime_ms": 610, "queued": true } }
```

### 4.3 Contacts

| type | data |
| --- | --- |
| `add_contact` | `{ "node_id": "...", "name": "Alice", "identity": "<base64 72B>", "verify_key": true }` |
| `remove_contact` | `{ "node_id": "..." }` |
| `get_contacts` | `{}` → replies `contacts` event `{ "contacts": [ { "node_id","name","identity","last_seen_ms" } ] }` |
| `contact_qr` | `{ "node_id": "..." }` → `contact_url` event with `openmesh://contact?node_id=...` |

### 4.4 Channels

| type | data |
| --- | --- |
| `create_channel` | `{ "name": "...", "psk": "<base64 32B>" }` (generates PSK if absent) → `channel_created` `{ "channel_id": "...", "name": "...", "psk": "<base64>", "public": false }` (PSK returned **once**, never again). The reserved `Public Mesh` name is rejected (`reserved_name`). |
| `join_channel` | `{ "name": "...", "psk": "<base64 32B>" }` or `{ "url": "openmesh://channel?..." }` → `channels` event; idempotent for an already-joined channel. Joining the built-in Public Mesh name+PSK returns the existing channel (`public:true`), never a duplicate; a lookalike `Public Mesh` name with a different PSK is rejected (`reserved_name`). |
| `leave_channel` | `{ "channel_id": "..." }` — refused for the built-in public channel (`forbidden`); normal channels are removed for this client. |
| `get_channels` | `{}` → `channels` event |
| `channel_invite` | `{ "channel_id": "..." }` → `channel_url` (`openmesh://channel?...`) |

#### Built-in Public Mesh channel

Every bridge creates/joins one deterministic public channel on startup (fresh store or restored
store) and re-creates it after a factory reset. It is **not private**: the 32-byte PSK is published
and anyone with the app can read/write it; sender signatures still prove *who* sent a message.

| Field | Value |
| --- | --- |
| name | `Public Mesh` |
| channel id | `a16d63142854cef4` (protocol-derived `SHA-256("openmesh/v1/chan" ‖ channel_key)[0..8]`, high bit set) |
| PSK (base64url) | `-w-KmLkWsRmxrtQqcPT2sXrlcTHTiaCNu1F-Qp_YqZI` |
| join URL | `openmesh://channel?name=Public%20Mesh&psk=-w-KmLkWsRmxrtQqcPT2sXrlcTHTiaCNu1F-Qp_YqZI` (clients derive the id from name+PSK; no id parameter needed) |

The API always shows it with `"public": true`; `leave_channel` returns `forbidden` and there is no
delete endpoint. It cannot be replaced by creating/joining a lookalike name. The older
`baac0f9144756da1` value is only a name-derived cosmetic invite identifier, **not** the on-air
address, and is not returned by the API.

### 4.5 Configuration and diagnostics

| type | data | effect |
| --- | --- | --- |
| `get_config` | `{}` | → `config` |
| `set_config` | partial config object | Applies at runtime; radio-only changes go to the radio. |
| `announce` | `{}` | Force an announce now. |
| `get_stats` | `{}` | → `stats` event (same shape as `status.mesh` + per-link counters). |
| `get_nodes` | `{}` | → `nodes` event `{ "nodes": [...] }`. |
| `get_messages` | `{ "peer": "...", "before_ms": null, "limit": 100 }` | → `messages` event `{ "messages": [...] }`. |
| `get_nodes_map` | `{}` | → `nodes` (clients can render from `node` events; this is the bulk fetch). |
| `radio_scan` | `{}` | Reserved; → `error{code:"radio_busy"}` when unsupported. |
| `get_backbone` | `{}` | → `backbone_status` + `config` (backbone section). See [BACKBONE.md](BACKBONE.md). |
| `set_backbone_config` | partial config object | Applies live where possible; returns `config`. |
| `backbone_kick` | `{ "node_id": "..." }` | Disconnects one backbone peer. |
| `backbone_rotate_token` | `{}` or `{ "kick_peers": true }` | Rotates the backbone token; returns it **once** in `backbone_token`. With `kick_peers` (default `false`) established backbone peers are disconnected after the rotation. |

### 4.6 Example exchange

```json
// client
{"v":1,"type":"send_message","id":"m1","data":{"to":"cd34…","text":"hi"}}
// server
{"v":1,"type":"send_result","id":"m1","data":{"msg_id":7,"est_airtime_ms":610,"queued":true}}
{"v":1,"type":"message","data":{"msg_id":7,"peer":"cd34…","from":"ab12…","to":"cd34…",
 "kind":"text","text":"hi","sent_at_ms":1760000000000,"outgoing":true,"delivered":false}}
// later
{"v":1,"type":"ack","data":{"msg_id":7,"peer":"cd34…","kind":"delivered","at_ms":1760000001234}}
```

---

## 5. REST endpoints

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/health` | Public liveness probe. |
| GET | `/api/status` | Same payload as the `status` event. |
| POST | `/api/admin/reset` | **Confirmed factory reset** (authenticated): clears messages/contacts/channels/nodes/attachments and activity, keeps the API token + radio config, optionally rotates the bridge identity, re-creates Public Mesh, announces and returns counts + the new node id. Body `{ "confirm": "WIPE", "new_identity": true }`; see §5.1. |
| POST | `/api/identity/backup` | **Export the node identity** (authenticated, `confirm: true`): returns `{ format: "OMBK1", backup: "<base64>", node_id, created_ms, kdf }`. Passphrase-encrypted (Argon2id + XChaCha20-Poly1305), `Cache-Control: no-store`, never returns or logs the seed. Body `{ "confirm": true, "passphrase": "…", "label"?: "…" }`; see §5.4. |
| POST | `/api/identity/restore` | **Restore a backup** (authenticated, `confirm: true`): verifies the passphrase/envelope, writes the seed atomically (0600) and returns `202 { ok: true, node_id, restart_required: true }`. The running engine keeps the old identity until restart; there is no live rotation. Body `{ "confirm": true, "passphrase": "…", "backup": "<base64>" }`; `409` wrong passphrase/tamper/version; see §5.4. |
| GET | `/api/config` | Same as the `config` event. |
| GET | `/api/nodes` | Array of node objects. |
| GET | `/api/nodes/:id` | One node. |
| GET | `/api/messages?peer=<id>&limit=100&before_ms=` | Direct message history. |
| GET | `/api/channels` | Channels (no PSKs); includes the built-in Public Mesh channel with `public: true`. |
| GET | `/api/messages/channel/:id?limit=100` | Group history. |
| POST | `/api/messages/:id/cancel?src=<node-id>` | Cancel an outgoing message/in-flight media transfer; returns `{ "ok": true, "cancelled": true, "msg_id": n }`, `404` for unknown ids, `400` for incoming/already-delivered messages, `409 ambiguous_msg_id` (with `candidates`) when several senders use the id and `src` is omitted, `already_cancelled: true` on repeat. The sibling `read`/`retry` routes accept the same optional `src` query parameter. |
| GET | `/api/contacts` | Contacts. |
| GET | `/api/attachments/:id` | Raw bytes with `Content-Type` from the stored metadata. |
| POST | `/api/attachments` | Raw body upload (`Content-Type` required, `X-OpenMesh-Filename` optional). Returns `{ "id": "att_…", "size": n, "sha256": "…" }`. Max 32 MiB. |
| GET | `/api/pages/authoring-key` | Bridge OMPage authoring key: `{ "site_key": "<64 hex>", "algorithm": "ed25519" }`, derived from the node identity's public key only (never the seed). `pages pack` uses it for production authoring. |
| POST | `/api/pages/sign` | Sign one canonical OMPage manifest body with the bridge node identity. JSON `{ "confirm": true, "manifest_body": "<base64 canonical ManifestBody>" }`; returns `{ "site_key", "signature": "<base64 64-byte Ed25519>", "envelope": "<base64 canonical ManifestEnvelope>" }`. `400` malformed/unsupported/missing confirm, `401` unauthenticated, `409` manifest site ≠ authoring key, `413` oversize. Deterministic and idempotent; never returns or logs the seed. |
| POST | `/api/pages/publish` | Publish a signed OMPage bundle (JSON; `confirm:true`). Verifies signature and every block hash before storing; `409` for rollback/equivocation, `413` for oversize. |
| POST | `/api/pages/delta` | Apply one base64 canonical OMPage delta to the cached base: JSON `{ "confirm": true, "delta": "<base64 PageDelta CBOR>" }` → `{ "ok":true, "site", "version", "index", "applied": { "updated", "added", "removed", "reused", "stale" }, "bytes" }`. The embedded target manifest is verified and bound to the stored base; old blocks keep the normal grace period and a private site stays session-private by default. `400` malformed/tampered/missing confirm, `401` unauthenticated, `409` wrong base version/hash, rollback, replay, equivocation, no cached base or incomplete cache, `413` delta/body over 4 KiB/16 KiB or quota. |
| GET | `/api/pages/sites` | Cached page sites (durable + session-private), newest LRU first. A site that matches a stored catalog hint gains `"source": "catalog"`; the hint is unverified and never changes the signed site record. |
| GET | `/api/pages/sites/:key` | Cached site metadata, page list, MIME and reader diagnostics. `?fetch=1&peer=<node-id>` explicitly pulls an uncached manifest (flow C, `202`). |
| GET | `/api/pages/sites/:key/page?path=<page-path>` | Exact page document bytes with its page MIME; omit `path` for the manifest index. `?fetch=1&peer=<node-id>` explicitly pulls an uncached manifest/block (`202`). |
| GET | `/api/pages/sites/:key/block/:id` | Exact bytes of one block referenced by the site's signed manifest: an image asset (`image/png`, `image/jpeg`, `image/webp` or `image/avif`) or a page document. Returns the signed MIME plus `X-OpenMesh-Site`, `X-OpenMesh-Block`, `X-OpenMesh-Version`, `X-OpenMesh-Size`, `X-OpenMesh-Asset` and `X-OpenMesh-Private`; the bridge re-hashes before serving. Token-authenticated; `404` unknown site/unreferenced/not-cached block, `400` non-64-hex id. This is the explicit image-tier read for the profile-aware "load image" action; it never accepts a URL or path. |
| GET | `/api/pages/catalog?fresh=1&limit=50` | Tracked Public Mesh catalog hints: `{ "updated_ms", "entries": [ { "site_key", "version", "title", "pages", "bytes", "updated_ms", "expires_ms"?, "channel"?, "description"?, "source", "first_seen_ms", "last_seen_ms", "fresh" } ] }`, sorted by `last_seen_ms` descending then site key. `fresh=1` keeps only unexpired hints within seven days; `limit` defaults to 50 and is capped at 200. Hints are unverified and clearable; opening one still verifies the signed manifest. |
| POST | `/api/pages/catalog/announce` | Confirm-gated publish of one canonical catalog: JSON `{ "confirm": true, "catalog": "<base64 canonical catalog CBOR>" }` → `202 { "id", "entries", "published": true }`. The document is sent as one attachment resource on the Public Mesh channel with no chat message. `400` malformed/limit/missing confirm, `401` unauthenticated, `409` stale or same-version-different entry against a tracked hint, `413` document/body/profile cap, `429` per-site announce limiter (`retry_after_ms`), `503` engine not running. |
| DELETE | `/api/pages/catalog` | Clear local catalog hints only → `{ "cleared": N }`; cached sites, blocks and pages are untouched. |
| GET | `/api/pages/cache` | Page-store bytes/sites/blocks, quotas, LRU evictions and session-private accounting. |
| DELETE | `/api/pages/cache` | Clear the page store; requires `{"confirm":true}` (or `?confirm=true`). A cache clear is not a mirror takedown and does not reset the mirror version/counter. |
| GET | `/api/pages/mirror` | Opt-in OpenWeb mirror status: redacted config, public mirror site key (`site_key`, `address`), effective enabled flag and metadata-only summary. The seed is never returned. |
| PUT | `/api/pages/mirror` | Replace the mirror config (`{"confirm":true,"config":{…}}`). Validates the allowlist, URL policy, entries, index page and limits; keeps the previous config on failure. `400` invalid/missing confirm, `401` unauthenticated, `409` operator key required or index-removal conflict, `413` body over 64 KiB. |
| POST | `/api/pages/mirror/refresh` | Refresh one entry (`{"confirm":true,"id":"…"}`) or all enabled entries (`{"confirm":true}`) → `202` metadata-only per-entry results. Rate-limited per entry (60 s) and per hour (10 by default); `429` with `Retry-After`. |
| GET | `/api/pages/mirror/state` | Per-entry last check/success/next check, version, consecutive failures, stale/source-gone flags, local source SHA-256, byte counts and validator presence. Never page text, source HTML or ETag/Last-Modified values. |
| DELETE | `/api/pages/mirror/entries/{id}` | Remove one entry. Requires `?confirm=true` (or `{"confirm":true}`); publishes a courtesy takedown version and purges after `takedown_grace_days` (30 days default). `?purge=true` deletes the site and its unreferenced blocks immediately. `400` missing confirm, `404` unknown entry, `409` index conflict or operator key required. |
| GET | `/api/events` | Server-Sent Events stream (optional convenience; WS preferred). |
| GET | `/` | Serves the built web app (`apps/web/dist`) when present. |
| GET | `/api/gateways` | Webhook gateway connectors with redacted config + delivery/inbound status. |
| PUT | `/api/gateways/:id` | Upsert one connector (env-var secret names only). |
| DELETE | `/api/gateways/:id` | Remove one connector. |
| POST | `/api/gateways/:id/test` | Send one signed test payload to the outbound webhook. |
| POST | `/api/gateways/:id/inbound` | HMAC-only inbound adapter callback (no bearer token); injects a channel message. |
| GET | `/api/backbone/links` | Outbound backbone links with per-link status (tokens redacted). |
| PUT | `/api/backbone/links/:name` | Add/update an outbound link (`openmesh://backbone?...` URL). |
| DELETE | `/api/backbone/links/:name` | Remove an outbound link. |

### 5.1 Confirmed factory reset (`POST /api/admin/reset`)

Authenticated (`Authorization: Bearer <token>`), JSON body:

```json
{ "confirm": "WIPE", "new_identity": true }
```

* `confirm` must be exactly `"WIPE"`; anything else is `400` with
  `{ "error": "confirmation_required", "code": "confirmation_required", "message": "…" }`.
* `new_identity` defaults to `true`. `true` **regenerates the bridge node identity** (new seed
  persisted to the identity file; API token and radio/config are kept); `false` clears data but
  keeps the current identity.
* Clears messages/history, contacts, channels, discovered nodes, attachment metadata + payload
  files, and the bounded activity log. Re-creates and joins the built-in Public Mesh channel.
* Announces the (new) identity immediately; existing WebSocket clients receive fresh `hello`,
  `channels` and `status` events. No reconnect/restart is required, but the reset is synchronous
  (the response is sent after the wipe/recreate/announce completes). With `new_identity: true`,
  **all old contacts and QR codes for this bridge become invalid**; clients should clear cached
  identities/contacts and re-add the bridge using the new node id.
* Success `200`:

```json
{
  "reset": true,
  "identity_changed": true,
  "old_node_id": "68102c09d9c0aeca",
  "node_id": "71b2c3d4e5f60718",
  "counts": {
    "messages": 12, "contacts": 3, "channels": 4, "nodes": 5,
    "attachments": 2, "activity": 9
  },
  "public_channel": {
    "channel_id": "a16d63142854cef4", "name": "Public Mesh",
    "psk_set": true, "public": true
  }
}
```

`counts` are records removed before the wipe (activity is the pre-clear log length). Errors: `401
unauthorized` without a valid token; `400` for malformed JSON or a wrong/missing `confirm`; `500
internal` if the wipe/recreate fails. The reset is recorded as one authenticated activity entry
after the log is cleared (request bodies/PSKs are never logged). Backbone links are not restarted
by this call; restart the bridge to complete identity rotation for configured backbone peers.

### 5.2 OpenWeb page bundles (v0.8)

The REST publish body is JSON (base64 is a loopback-API rendering, never an on-air format):

```json
{ "confirm": true,
  "manifest": "<base64 canonical ManifestEnvelope>",
  "blocks": { "<64-hex block id>": "<base64 exact block bytes>" },
  "public": true,
  "pinned": true }
```

Every referenced page/asset block is required; extra unreferenced blocks are ignored. The bridge
derives the site key from the signed body, verifies the Ed25519 manifest signature and each
SHA-256 block hash, then stores the envelope and blocks atomically. Page documents are served as
`application/openmesh-page+cbor` or `+json`; they are data, never inline active content.
`public:false` marks a private site (session-only by default), and `pinned:true` is the author-site
LRU exemption (up to 25 % of the quota). `GET /api/pages/sites/:key/page` returns `400` for an
invalid path/key, `404` for an unknown site/page or missing block, and `413` for oversize publish
bodies or quota violations. A request with `fetch=1` for an uncached site/page returns `202`
`{ "requested": true, "kind": "manifest"|"block", … }` and reports progress through
`page_fetch_progress`.


### 5.3 OpenWeb URL mirroring (v0.9, opt-in)

Mirroring (ADR-0019, `docs/design/pages-mirroring.md` §7.5) is a bridge operator feature, off by
default. It is not a browser or proxy: one configured HTTPS URL per OMPage page, at most four
pages, one dedicated mirror site key, no crawling and no arbitrary-URL fetch endpoint. The mirror
site is stored in the existing page store (`source: "mirror"`, pinned by default) and served by
the existing page read/flow-C paths. The mirror config/state is `<data-dir>/pages-mirror.json`
(0600); the sealed key is `<data-dir>/pages-mirror.key` (0600, ADR-0014 envelope, never the node
identity seed).

```json
GET /api/pages/mirror
{ "config": { "version": 1, "enabled": true, "operator": "oslo-backbone", "contact": "",
              "allow_hosts": ["example.org"],
              "entries": [ { "id": "index", "path": "index",
                             "source_url": "https://example.org/", "enabled": true,
                             "refresh_s": 86400 } ],
              "limits": { "max_pages": 4, "max_source_bytes": 262144,
                          "max_output_bytes": 4096, "timeout_ms": 20000,
                          "max_redirects": 3, "max_concurrent_fetches": 2,
                          "min_refresh_s": 900, "default_refresh_s": 86400,
                          "max_versions": 2, "manual_refresh_min_interval_s": 60,
                          "max_manual_refreshes_per_hour": 10,
                          "takedown_grace_days": 30, "pin": true } },
  "mirror": { "site_key": "<64 hex>", "address": "om://<64 hex>",
              "sanitizer": "omp-mirror-html/1", "enabled": true, "key_present": true,
              "pinned": true, "version_counter": 3, "published_version": 3,
              "published_body_hash": "<64 hex>", "published_pages": 1,
              "published_bytes": 2140, "takedown": null,
              "load_error": null, "key_error": null },
  "summary": { "entries": 1, "enabled_entries": 1, "last_checked_ms": 1767225600000,
               "next_check_ms": 1767312000000, "stale_entries": 0,
               "source_gone_entries": 0, "source_bytes": 1200,
               "output_bytes": 2140, "published_version": 3, "version_counter": 3 } }
```

`PUT /api/pages/mirror` returns the same status shape. The status payload also carries top-level
`enabled`, `mirror_site_key`, `version_counter` and `operator` aliases for CLI/web clients; `PUT`
accepts both `{"confirm":true,"config":{…}}` and the config fields at the top level (plus
`confirm`). `POST /api/pages/mirror/refresh` accepts `id` (or the `entry` alias) and returns
`202 { "ok": true, "manual": true, "queued": 1, "changed": 0, "unchanged": 1, "failed": 0,
"results": [ { "id", "path", "status": "published"|"unchanged"|"not_modified"|"failed",
"version"?, "error"?, "source_bytes", "output_bytes", "duration_ms" } ] }`. A version is bumped
only when the signed
page set (page bytes, titles, paths or provenance map) changes; `304` or a source change confined
to dropped content leaves the version unchanged. `version_counter` survives `DELETE
/api/pages/cache`; a cache-clear republish reuses the same version/`updated_ms` envelope.

`GET /api/pages/mirror/state` adds `mirror_site_key`, `address`, `version_counter`,
`published_*`, `takedown` and per-entry `entries` with the fields above plus `version`,
`consecutive_failures`, `stale`, `source_gone`, `last_error`, `source_sha256`, `etag_present` and
`last_modified_present`. All values are metadata; page text, source HTML and validator values are
never returned. `DELETE /api/pages/mirror/entries/{id}` returns
`{ "ok": true, "id", "removed": true, "purge": false, "version": N, "takedown": true,
"takedown_state": { "since_ms", "purge_after_ms", "source_url", "version" } }` or
`{ "ok": true, "id", "removed": true, "purge": true, "takedown": false,
"site_purged": true }`.

Fetch policy (all rechecked on every redirect): HTTPS only, port 443, no userinfo/query/fragment,
exact host allowlist, resolve immediately before connect and reject any non-global/private/
link-local/loopback address, pin the client to the checked addresses, no proxy environment,
cookies, credentials, Referer or client certificate, `Accept-Encoding: identity`, 256 KiB streamed
cap, 20 s total deadline and at most three redirects. The sanitizer is text-only
(`omp-mirror-html/1`); it never executes or fetches anything.

### 5.4 Identity backup and restore (v1.0)

Both routes are token-authenticated, confirm-gated (`"confirm": true`, a boolean), body-bounded
(8 KiB) and rate-limited to 8 attempts per rolling minute per bridge process; a `429` carries
`Retry-After`. Responses are marked `Cache-Control: no-store, max-age=0`, `Pragma: no-cache` and
`Referrer-Policy: no-referrer`. Neither route accepts or returns the seed as text; activity-log
entries are metadata only (`export identity backup`, `restore identity backup (written; restart
required)`).

```json
POST /api/identity/backup
{ "confirm": true, "passphrase": "…", "label": "phone backup" }

200
{ "format": "OMBK1",
  "backup": "<base64 OMBK1 envelope>",
  "node_id": "68102c09d9c0aeca",
  "created_ms": 1767500000000,
  "kdf": { "name": "argon2id", "m_cost": 19456, "t_cost": 2, "p_cost": 1,
           "salt": "<base64 16-byte salt>" } }
```

The envelope is `magic("OMBK1") || header_len:u32 BE || canonical-CBOR header || ciphertext(48)`.
The header carries `v`, `kdf`, `salt`, optional `label`, `nonce`, `m_cost`, `p_cost`, `t_cost`,
`node_id` and `created_ms`; the seed is sealed with XChaCha20-Poly1305 using
`AAD = "openmesh/v1/identity-backup" || header`. Defaults are the OWASP Argon2id parameters
(m=19456 KiB, t=2, p=1); import bounds are m=8192–262144 KiB, t=1–10, p=1–8. The full normative
contract is [`docs/design/identity-backup.md`](../design/identity-backup.md).

```json
POST /api/identity/restore
{ "confirm": true, "passphrase": "…", "backup": "<base64 OMBK1 envelope>" }

202
{ "ok": true, "node_id": "71b2c3d4e5f60718", "restart_required": true }
```

Restore verifies the magic, exact length, canonical-CBOR header, version, KDF bounds, salt/nonce
lengths and AEAD tag before writing anything. `400` covers malformed JSON/backup, unknown fields, a
passphrase outside 8–256 bytes and a structurally invalid envelope; `409` covers a wrong
passphrase, tampered ciphertext/header (`wrong_passphrase_or_tampered`), an unsupported version/KDF
and a seed/node-id mismatch; `413` covers an oversized body/envelope. On success the seed file is
replaced atomically with mode 0600 using the normal at-rest writer, but the **running engine keeps
the old identity**: no announce, `hello` or snapshot update happens, and contacts/QR codes keep
referring to the old node id until the bridge restarts. Never describe this route as a live
identity rotation.

---

## 6. Attachments

1. The client compresses images / encodes voice locally (target size from `est_airtime_ms`
   budgets; the UI shows estimated airtime before sending).
2. `POST /api/attachments` with raw bytes → `{ id, size, sha256 }`.
3. `send_message` with `attachment_id` (image/voice) or `send_group_message` likewise.
4. The bridge creates an `AttachmentRef`, sends a manifest message, streams chunks, and emits
   `resource_progress` events. Outgoing message objects show `attachment.progress`.
5. Incoming attachments are stored by the bridge and served from `/api/attachments/:id`; the
   `message` event includes the id and metadata.

Attachment ids are `att_<12 hex>`; storage lives under `~/.local/share/openmesh/attachments/`.

---

## 7. Versioning

* The `v` field gates breaking changes to this API.
* New event/command types MAY be added at any time; clients MUST ignore unknown `type`s.
* Fields MAY be added to `data` objects; clients MUST ignore unknown fields.
* Removing or renaming a field requires a `v` bump and a bridge release note.


---

## 8. Backbone control surface

Backbone mode (always-on TCP relay with a public port and a control panel) adds a small set of
REST endpoints and WS events on top of this API. The full contract — OBB/1 handshake, peer
accounting, configuration fields, setup payload and security model — lives in
[BACKBONE.md](BACKBONE.md).

| Method | Path | Auth | Purpose |
| --- | --- | --- | --- |
| GET | `/api/backbone` | yes | Backbone config + live totals (token redacted) |
| GET | `/api/backbone/peers` | yes | Connected peer list with per-peer counters |
| POST | `/api/backbone/config` | yes | Partial live update (enable/bind/port/max_peers/allowlist/store_forward/public_host) |
| POST | `/api/backbone/token/rotate` | yes | New token returned once; the old token is invalidated for new handshakes. Optional JSON body `{ "kick_peers": true }` disconnects established peers after the rotation (default `false`) |
| DELETE | `/api/backbone/peers/:node_id` | yes | Kick a peer |
| GET | `/api/backbone/setup` | yes | Onboarding steps, firewall commands, systemd unit, connection string |
| GET | `/api/backbone/qr.svg` | yes | QR code of the connection string |
| GET | `/api/backbone/links` | yes | Outbound links with per-link status (tokens redacted) |
| PUT | `/api/backbone/links/:name` | yes | Add/update an outbound link |
| DELETE | `/api/backbone/links/:name` | yes | Remove an outbound link |

When the bridge is not in backbone mode these endpoints return
`{"enabled": false}` (HTTP 200) rather than 404, so the panel can offer to enable backbone mode
with one click (`POST /api/backbone/config {"enabled": true}`). Outbound links work in any mode
and are described in [BACKBONE.md §7b](BACKBONE.md).

Token rotation invalidates the old token for new handshakes only; established peers keep their
session. Pass the optional body `{ "kick_peers": true }` to `POST /api/backbone/token/rotate` (or the
`backbone_rotate_token` command with the same field) to disconnect all of them after the rotation,
or `DELETE /api/backbone/peers/:node_id` to drop a single peer. A non-boolean `kick_peers` is a
`bad_request` error (`400` over REST).

## 9. Gateways and remote MCP

Webhook gateways bridge channels to external services through signed HTTP adapters; remote MCP
over HTTP is opt-in on the same listener at `/mcp`. Both are disabled by default and documented in
[remote-operations.md](../guides/remote-operations.md) (operator guide), ADR-0012 and the machine
contract `docs/api/openapi.json`. Security rules: env-only secrets, HMAC-signed inbound callbacks,
loopback default, read-only MCP scope unless explicitly enabled, and activity-log audit for every
write. A gateway leg is no longer end-to-end encrypted — its operator sees the bridged plaintext.
