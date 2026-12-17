# OpenMesh firmware

**Firmware version:** 1.0.2 · legal-maximum region table, board PA caps and the warning-gated
regulatory override (see §3.1).

One C++17 codebase for all four reference boards: Seeed SenseCAP T1000-E (nRF52840 + LR1110),
RAK WisBlock 4631 in the solar enclosure (nRF52840 + SX1262), Seeed SenseCAP Solar Node P1
(nRF52840 + SX1262 + GNSS) and Heltec Wireless Tracker (ESP32-S3 + SX1262 + GNSS + TFT).

The protocol core (`lib/openmesh/`) is **Arduino-free** and mirrors the normative OMP/1 spec in
`docs/architecture/PROTOCOL.md`. All hardware access (radio, flash, USB/BLE, ADC, GNSS UART, RNG,
sleep) is injected through small HAL interfaces, so the same code runs on a host for tests.

```
firmware/
├── platformio.ini              envs: t1000e, rak4631_solar, seeed_solar, heltec_tracker, native
├── boards/                     pin maps + role defaults (own code; sources cited in NOTICE)
│   ├── board.h / board_select.h
│   └── t1000e.cpp  rak4631_solar.cpp  seeed_solar.cpp  heltec_tracker.cpp
├── lib/openmesh/               portable protocol library (no Arduino includes)
│   ├── include/openmesh/       om_types, om_cbor, om_sha256, om_identity, om_messages,
│   │                           om_dedup, om_region, om_store, om_sequence, om_companion,
│   │                           om_gps, om_power, om_engine
│   ├── src/                    implementations
│   └── third_party/monocypher/ Monocypher 4.0.2 (BSD-2/CC0) + RFC 8032 ed25519 module
├── src/
│   ├── main.cpp                radio loop, companion link, GPS/battery, announce scheduler
│   └── hal/                    RadioLib, LittleFS/InternalFileSystem, USB CDC + BLE NUS, ADC
├── test/test_protocol/         host unit + integration tests and golden-vector replay
├── ci/host_tests.sh            compiler-light host test runner (zig or gcc)
├── ci/build.yml                GitHub Actions matrix (copy to .github/workflows/firmware.yml)
├── NOTICE                      third-party licences and pin-map sources
└── README.md                   this file
```

---

## 1. Build and flash matrix

| Environment | Board | Radio / PA cap | Flash | Upload |
| --- | --- | --- | --- | --- |
| `t1000e` | Seeed SenseCAP T1000-E | LR1110 / **15 dBm** | 1 MiB internal, UF2 bootloader | UF2 copy / `nrfutil` |
| `rak4631_solar` | RAK WisBlock 4631 (solar enclosure) | SX1262 / **22 dBm** | 1 MiB internal, UF2 bootloader | UF2 copy / `nrfutil` |
| `seeed_solar` | Seeed SenseCAP Solar Node P1 | SX1262 / **22 dBm** | 2 MiB QSPI, UF2 bootloader | UF2 copy / `nrfutil` |
| `heltec_tracker` | Heltec Wireless Tracker V1.1 | SX1262 / **22 dBm** | 8 MiB, Espressif bootloader | esptool / WebSerial |
| `native` | host (no hardware) | — | — | `pio test -e native` |

The PA cap is absolute: effective TX power is `min(region legal max, board PA cap)`, and the
regulatory override can never exceed it. The single source of truth is `boards/board.h`
(`kPaCaps[]`).

```bash
python3 -m pip install -U platformio
cd firmware
pio run -e t1000e                    # build (also rak4631_solar, seeed_solar, heltec_tracker)
pio run -e heltec_tracker -t upload  # esptool over USB
pio test -e native                   # host protocol tests

# hardware-free fallback if PlatformIO's native compiler is unavailable:
./ci/host_tests.sh
```

**Flashing end users:** use the web flasher (`apps/flasher/`) or the Linux CLI
(`tools/flash/openmesh-flash`); the step-by-step guide is `docs/guides/flashing.md`. Board-by-board
instructions, pins and power numbers are in `docs/hardware/boards.md`. Release artefacts are
packaged by `firmware/ci/package_images.sh` (UF2 via uf2conv, merged ESP32 image via esptool, plus
`.sha256` sidecars), and both the Release and Firmware workflows run that path.

The three nRF52 environments use the Meshtastic `platform-nordicnrf52` fork only for board
definitions (`tracker-t1000-e`, `wiscore_rak4631`, `seeed_solar_node`) and the Adafruit nRF52
Arduino core; no Meshtastic application source is used. Pin maps are our own files, derived from
public hardware documentation and cited in `NOTICE`.

> **Build verification status (honest):** the portable protocol library, the host test suite and
> the golden-vector replay are compiled and executed locally (see §2). All four hardware
> environments build locally with PlatformIO 6.2.0 (`t1000e`, `rak4631_solar`, `seeed_solar`,
> `heltec_tracker`); the Heltec target also relies on the in-tree ESP32 variant and HAL
> enablement present in this working tree. The CI workflow in `ci/build.yml` builds the full
> matrix; exact local commands are above. Hardware bring-up (radio, GNSS baud/ADC calibration,
> sleep current) remains unverified for boards that have not been flashed — see §8.1 and §9.

---

## 2. Verification performed

Host tests exercise the frozen wire format (address-class bit, binary announce, TTL-independent
AAD, `msg_ref`, 34-byte resource AAD, companion CRC/SLIP) plus crypto known-answer vectors,
dedup/store, engine relay/store-forward and companion framing:

```
$ ./ci/host_tests.sh
==> compiler: zig c++
==> running firmware protocol tests
...
75 test case(s), 4463 assertion(s), 0 failure(s)
RESULT: PASS
```

The same suite runs under PlatformIO's native environment (verified locally by putting zig
`gcc`/`g++`/`ar` shims on `PATH`; on a machine with gcc it works directly):

```
$ pio test -e native
75 test cases: 75 succeeded
```

Golden vectors in `protocol/vectors/*.json` are replayed as part of the same run. All seven files
(`frame`, `identity`, `announce`, `seal`, `app_message`, `resource`, `companion`) pass
byte-for-byte: frame encode/decode/AAD (including the clear-text `StoreOffer`/`StoreWant` case),
seed→identity/channel/DM-key derivation, fixed-message Ed25519 signatures, opening the
fixed-nonce seal vectors in both DM directions and on a channel, complete sealed-body layouts
(identity hint included), binary announce body/signature/TTL-derived hops, canonical
AppMessage/Ack CBOR, resource blob/manifest/chunk/AAD-34 layout and ACK bitmaps, and companion
payload/chunk/CRC/SLIP encoding. The vector replay adds ~950 assertions on top of the unit tests; seven additional v0.5.0 cases
cover the region table, profile bandwidth validation, board PA caps, effective power policy, duty
override capacity/blocking, frequency validation and override persistence.
The suite also covers the ADR-0017 data-safety layer: sequence-slot alternation/CRC/read-back,
maximum-valid-slot boot recovery, both-invalid fail-closed refusal, epoch/factory reset, RNG fault
injection for identity/key/nonce/frame generation, and atomic store snapshots (commit, interrupted
write, corrupt tail, read-back and legacy migration). If a vector file is missing (partial
checkout) the loader prints a visible `SKIP` and the suite still passes.

---

## 3. Roles and behaviour

| Role | Selected by | Behaviour |
| --- | --- | --- |
| `tracker` | board default on T1000-E / Heltec, or `node.class=tracker` | Announces every 30 min ±10 %, shares GNSS position every 5 min (channel, falling back to a direct message to a known gateway/repeater because a signed `GroupMessage` usually exceeds one frame), telemetry every 15 min, low-battery policy, USB/BLE companion. |
| `repeater` | board default on RAK solar / Seeed solar | Announces every 60 min, floods every floodable frame with TTL−1, retains encrypted `Data`/`Resource` envelopes for unicast destinations (72 h / 48 envelopes), offer-want replay, no position sharing. With the opt-in v0.9 page cache it can also cache and re-serve public page blocks (§3.3). |
| `gateway` | `node.class=gateway` | Repeater plus telemetry beacons. WiFi/Ethernet bridging is v0.2+; the ESP32-S3 hardware is present. |
| `client` | companion `ConfigSet` | Radio as a modem: app owns messaging; radio still relays/announces in standalone mode. |

A radio with no app attached keeps announcing, relaying and storing (standalone repeater mode).
Role, region, profile, TX power, custom frequency, duty override, TTL, store toggle and position
sharing are settable at runtime through the companion API. Region/profile/power/frequency changes
are applied to the radio without a reboot (`hal::Radio::reconfigure`); a profile whose bandwidth
exceeds the new region's legal maximum is rejected (or falls back to `LONG_FAST` on EU433 /
`MEDIUM_FAST` elsewhere when a region change invalidates the current profile).


## 3.1 Legal maxima, board PA caps and the regulatory override (v0.5.0)

> **Not legal advice.** The values below are our best reading of CEPT ERC/REC 70-03 Annex 1, the
> Norwegian Nkom/EEA framework and the Meshtastic region table, cross-checked 2026-11. National
> law changes and antenna gain change effective radiated power. **Verify your local rules** — the
> power values are EIRP ceilings and a high-gain antenna can push you over the limit.

Region table v2 (mirrored byte-for-byte in `lib/openmesh/src/om_region.cpp` from
`crates/openmesh-core::util::REGIONS`; host test `test_region_table_v2` pins the numbers):

| Region | Centre (kHz) | Max power (dBm EIRP) | Duty cycle | Max BW (kHz) |
| --- | --- | --- | --- | --- |
| `EU868` (incl. Norway) | 869 525 | 27 | 10 % | 250 |
| `EU433` (new in v0.5.0) | 433 920 | 10 | 10 % | 250 |
| `US915` | 915 000 | 30 | none (fair use) | 500 |
| `AU915` | 915 000 | 30 | none (fair use) | 500 |
| `IN865` | 865 000 | 30 | none | 250 |
| `KR920` | 920 000 | 23 | none | 250 |
| `AS923` | 923 200 | 20 | 10 % | 250 |

**Defaults are the legal maxima.** On boot the firmware sets
`tx_power_dbm = min(region.max_power_dbm, board.max_tx_power_dbm)` and configures the duty-cycle
token bucket from the region. Board PA caps are hard limits (never exceeded, even with the
override):

| Board | Radio | PA cap |
| --- | --- | --- |
| Seeed T1000-E | LR1110 | 15 dBm |
| RAK4631 solar | SX1262 | 22 dBm |
| Seeed Solar P1 | SX1262 | 22 dBm |
| Heltec Wireless Tracker | SX1262 | 22 dBm |

**Profile validation:** a preset whose `bw_khz` exceeds `region.bw_khz` is rejected by
`ConfigSet radio.profile` (clients get an `Event{kind:"error", detail:"profile_bw_exceeds_region_bw"}`);
`SHORT_TURBO` (500 kHz) is therefore only selectable in US915/AU915. A region change that
invalidates the current profile falls back to `LONG_FAST` on EU433 and `MEDIUM_FAST` elsewhere.

**Override (advanced / emergency use only).** Three companion `ConfigSet` keys expose the
regulatory override fields from `docs/design/regulatory-and-regions.md` §2.3:

| Key | Meaning |
| --- | --- |
| `radio.duty_override` | `-1` legal region duty (default) or `0..100` %; `0` means "no transmissions". Re-configures the token bucket live. |
| `radio.frequency` | custom centre in kHz (`0` clears). Validated against the radio range 150 000–960 000 kHz; out-of-range is rejected. |
| `radio.tx_power` | requested power; clamped to `min(legal region max, board PA cap)` unless another override field is active, in which case it may rise to the **board PA cap only**. |

When an override exceeds the legal defaults (`overrideActive()`), the firmware:

* logs the full warning over the serial console once per activation,
* emits a companion `Event{kind:"error", detail:"regulatory_override_active"}`,
* reports `override_active=1`, `duty_pct`, `tx_power_dbm` and `frequency_khz` in the companion
  `Stats` reply (no wire/telemetry schema change — golden vectors are unchanged).

The warning string surfaced on every path is the contract text verbatim:

> Regulatory override active — transmissions may violate local radio regulations and void your
> radio's certification. Use only in a life-threatening emergency where local law permits. You
> are responsible for compliance and for any interference or damage.

Override settings (duty, power request, custom frequency, together with region/profile/mesh
settings) are persisted to `om_cfg.bin` on an accepted `ConfigSet` and restored on the next boot;
a corrupt or missing file falls back to board defaults. Enabling an override from the firmware
companion API does **not** require the typed acknowledgement — the bridge/CLI/UI own that gated UX
per the contract; the firmware companion link is a local, physical-access trust boundary (see
`docs/architecture/COMPANION-API.md` §6). Treat the CLI/web surfaces as the acknowledgement gate
and do not expose the raw serial/BLE link to untrusted users.

---

## 3.2 Hardware status indicators

> **Status:** shipped in **v1.1.0**. The firmware version string is `1.1.0`.

The firmware drives the board's notification LED and (where fitted) a buzzer from a small
non-blocking, allocation-free state machine in `lib/openmesh/om_indicators.{h,cpp}`. It is the
single owner of the notification LED and buzzer; other firmware code requests an event instead of
driving those pins. Patterns are advanced with caller-injected monotonic milliseconds
(`update(now_ms)`): no `delay()`, no clock reads, no heap. The normative contract (priority, queue,
cooldowns, quiet semantics, tests) is [docs/design/indicators.md §3](../docs/design/indicators.md).

| Event | Pattern (on ms / off ms; L = light, S = chirp) |
| --- | --- |
| Boot | light held on continuously until another event (no sound) |
| Ready | 80/120 L+S, 80/0 L |
| LinkUp | 40/0 L |
| CompanionConnected | 120/120 L, 120/0 L |
| DirectMessage | 60/100 L+S, 60/100 L+S, 60/0 L |
| ChannelMessage | 60/100 L+S, 60/0 L |
| Delivery | 200/0 L+S |
| TxDenied | 40/80 L+S, 40/80 L+S, 40/80 L+S, 40/0 L |
| LowBattery | 200/200 L+S, 200/200 L, 200/0 L |
| CriticalBattery | 80/120 L+S, 80/120 L+S, 80/120 L, 80/120 L, 80/0 L |
| ChargeComplete | 60/120 L+S, 60/240 L, 60/0 L (battery full) |
| ButtonPress | 30/0 L |
| ButtonLongPress | 80/100 L+S, 80/0 L |
| Error | 200/200 L+S, 200/200 L, 200/200 L, 200/0 L |

The chirp duration of a step equals its light-on duration. `LinkUp` is the first frame received
from the radio (a non-empty read; also used for a received announce); `Delivery` is an ACK or a
replayed store-and-forward envelope; `TxDenied` is a duty-cycle budget drop, a refused TX request
or a radio TX failure; `ChargeComplete` is the T1000-E's charge-done status (P1.04 `CHARGE_DONE`,
battery full), not the start of charging.
Queued patterns play with a **40 ms off gap** between them so two patterns never merge into one
visible pulse. `Boot` is a **held** light, not a timed pattern. The firmware cannot signal "device
off": no board has a firmware-controlled power latch and the LED is off when the MCU is off, so
only device-on is shown.

**Configuration.** Four `ui.*` keys (in the §5 table): `ui.led` (default 1), `ui.sound` (default
**0 on every board** — sound is opt-in until the buzzer is bench-verified, so solar nodes stay
muted and RAK18001 sound is opt-in), `ui.quiet` (default 0) and `ui.heartbeat` (default 1 on the
non-solar T1000-E and Heltec Tracker, 0 on the two solar boards).

**Quiet mode.** `ui.quiet=1` suppresses **all** light and sound — including boot, ready, button and
error patterns — and clears pending patterns. The boot indication is requested only after the
persisted configuration is loaded, so a saved `ui.quiet=1` keeps the node dark at boot.
`ui.led=0` disables light only, `ui.sound=0` disables sound only; quiet overrides both.
`ui.heartbeat=0` disables only the idle heartbeat (a 10 ms flash every 10 s) and leaves event
patterns untouched.

**Persistence.** `om_cfg.bin` is **v5** in v0.9.0: after the v4 UI flags byte come
the page-cache keys (enable byte, `u32` `pages.max_bytes`, `u32` `pages.ttl`), then the CRC32. The
loader accepts **90-byte v2, 91-byte v3, 92-byte v4 and 101-byte v5 files** (total file bytes
including the 4-byte CRC32; bodies 86/87/88/97 bytes), so older configs survive: the v2–v4 page
keys keep their board/bootstrap defaults (cache off, quota = compiled cap, TTL 0). The in-tree
loader never accepted v1; v1 is not claimed.

**Board limits.** The firmware cannot invent a colour the hardware does not have and never claims
to. The T1000-E has **one physical indicator with two GPIO channels**: green (P0.24) and red
(P0.03, the channel used for the notification patterns), while green is kept off — there is no
blue channel and the part is not RGB. RAK4631 uses its **blue** LED (P1.04) and leaves the green
LED (P1.03) off; the Seeed Solar P1 and Heltec Tracker LED colours are not documented. On those
boards the meaning is carried by the patterns, never by colour. The T1000-E buzzer is enabled once
(P1.05) and then driven as an on/off chirp on the tone line (P0.25) — whether the fitted part is
active (audible with a steady level) or passive (needs a PWM tone) is unverified on hardware, so
T1000-E sound is best-effort until hardware QA; the RAK4631 buzzer pin is for the optional RAK18001
and is silent if not fitted. Sound is **off by default on every board** (`ui.sound=0`, opt-in until
bench-verified). The T1000-E exposes P1.03 (`CHARGE_STA`, actual charging state) but only P1.04
(`CHARGE_DONE`, charge complete / battery full) is modelled — P1.03 is **not modelled** because its
polarity is bench-unverified. Boards with no charge-done sense never show the battery-full pattern,
and a board without the hardware compiles and behaves as "no indicator". Full pin and default
matrix: [docs/hardware/boards.md §2.5](../docs/hardware/boards.md).

**No wire, dependency or vector change.** There is no OMP/1 wire change, no new dependency, no
`PROTO_VERSION` bump and no `protocol/vectors/` or protocol-spec edit. The companion `Config`
message is unchanged (generic CBOR entries array); the firmware's internal Config decode capacity
is raised 12 → 15 so a response can carry the implemented 15-key set. User-facing wording lives in
the help topic [Lights, sounds and button feedback](../content/help/hardware-indicators.md).

---

## 3.3 Opt-in repeater / room-server page cache (v1.0.0)

> **Status:** shipped in **v1.1.0**. The firmware version string is `1.1.0`; no wire/vector change.
> Contract: [docs/design/pages-repeater-cache.md](../docs/design/pages-repeater-cache.md).

A repeater or room server can cache public OMPage blocks and signed manifests, and answer flow-C
requests (`OM/page/1 root <site>` / `OM/page/1 block <block>`) from flash. The cache is **off by
default** and never stores private content:

* **Ingest** happens only when `pages.cache=1`, the resource is an Attachment page-MIME resource
  (manifest or page) that arrived on a channel the firmware marks **public**, the sealed blob hash
  matches, the blob decrypts and (manifests only) the Ed25519 site signature verifies. Direct
  messages and private channels are never cached. The built-in default channel is marked public at
  boot; companion-added channels stay private.
* **Unit and quota:** one 2 KiB slot per page document or manifest. Per-board compiled ceilings are
  derived from the documented flash size (1 MiB → 16 KiB / 8 slots, 2 MiB → 32 KiB / 16 slots,
  8 MiB → 64 KiB / 32 slots) and `pages.max_bytes` can only lower them. The cache lives on
  `InternalFS`/LittleFS (internal flash); the Seeed P1's 2 MiB QSPI and the Heltec module's 8 MiB
  are not used by that backend, so those figures are conservative fractions of the documented
  total. This is a size policy, not a flash-wear measurement; endurance remains hardware QA.
* **LRU + dedup:** content-addressed blocks are stored once; eviction is least-recently-used.
  `pages.ttl` (seconds, default 0) adds optional age expiry. Persistence is per-block blobs plus a
  small CRC-checked index; every block write is read back and compared before it can be indexed.
* **Flow C:** only cached public manifests/blocks are served, rate-limited to 1 req/s and 60/min
  per sender, with no crawling or proxying. Responses use the ordinary direct resource path
  (manifest + paced 180-byte chunks, window/complete ACKs) and respect the duty-cycle token bucket
  and companion-priority policy (serving pauses while an app is attached/active). A miss is silent.
* **Clearing:** `Engine::clearPageCache()` is the factory-reset hook; disabling the cache stops
  ingest/serving but does not erase it. v0.9 firmware has no separate factory-reset companion
  command (the companion `Reset` type only reboots).

The cache core is Arduino-free (`lib/openmesh/om_pages.{h,cpp}`) and host-tested; a build with
`OM_PAGE_CACHE_BYTES=0` compiles it out and no-ops. New `Stats` entries: `pages_blocks`,
`pages_bytes`, `pages_served`, `pages_evictions`.

---

## 3.4 Data safety: durable sequences, atomic store snapshots and fail-closed RNG (ADR-0017)

The firmware half of ADR-0017 is implemented in `lib/openmesh/` and is host-tested. **No wire
format, golden vector or dedup/TTL behaviour changed.** The storage backend remains the
file/blob `StorageBackend` in `om_store.h`; the layouts below are private to the firmware.

### 3.4.1 Wear-leveled sequence slots

Two fixed 16-byte slots (`om_seq.s0`, `om_seq.s1`) alternate. All multi-byte fields are
big-endian:

```
offset size field
0      4    magic "OQ01"
4      4    epoch
8      4    next_seq      (the next value to hand out)
12     4    crc32(bytes 0..11)
```

* **Allocation.** A sequence is handed out only after the *older* slot has been written with the
  incremented `next_seq`, read back, and verified byte-for-byte and by CRC. The sequence is never
  returned if save or read-back fails; the frame is aborted (no transmission).
* **Boot.** The engine validates both slots and selects the maximum by `(epoch, next_seq)`. One
  corrupt/partial slot is ignored; the valid slot wins.
* **Both slots invalid or unreadable.** The engine latches fail-closed: no local origination and
  no relay transmits, and an `Error` event with detail `sequence_unavailable` is queued. A board
  with genuinely empty storage (neither slot nor the legacy blob exists) initialises epoch 1 /
  `next_seq` 1 and commits slot 0 before the first transmission. A host/native build with **no**
  `StorageBackend` (the protocol-only test configuration) keeps a RAM-only counter; every real
  board build passes the persistent backend.
* **Power loss.** The interrupted write always targets the older slot, and no sequence is returned
  until the new slot verifies, so a reboot cannot reuse a number that was already transmitted.
  Unrelated post-commit corruption of the *newest* slot falls back to the previous counter under
  the ADR's maximum-valid rule; hardware fault injection should cover that case.
* **Migration.** The pre-ADR `om_seq.bin` blob (`"OMQ", version, last seq`) is read at boot,
  migrated to epoch 1 / `last+1`, verified, and then removed.
* **Factory reset.** `Engine::factoryReset()` increments the epoch, commits `next_seq = 1` to the
  older slot (so a failed reset leaves the pre-reset state intact), then retires the other slot
  and the legacy blob. Old records can never compare as newer. It also clears the store and its
  snapshots plus the page cache; identity rotation is a separate operation (and must accompany a
  reset if the same node id must not reuse wire sequence values).
* **Wear.** Each locally originated frame costs one 16-byte slot write plus filesystem metadata;
  the other slot is never touched. No endurance number is claimed here: flash wear must be
  measured on real boards (ADR-0017 §2.4). There are no fabricated figures in this README.

### 3.4.2 Atomic store records

`StoreOffer`/`StoreWant` behaviour and the in-RAM bounds (`OM_STORE_CAPACITY`) are unchanged. The
persisted store is now a whole snapshot in one of two slots (`om_store.s0`, `om_store.s1`), never
overwritten in place:

```
record:  magic "OMR1" | epoch u32 | payload_len u32 | crc32(payload) u32 | payload
payload: used u8 | dst 8 | src 8 | msg_ref u32 | seq u32 | stored_at u32 |
         expires_at u32 | frame_len u8 | frame[240]          (274 bytes)
slot:    records... | magic "OMC1" | epoch u32 | records_len u32 | record_count u32 |
         crc32(record region) u32
```

* The record header precedes its payload, so a reader can reject an incomplete record without
  trusting its length. The slot **commit trailer is last**: a save is committed only after the
  complete slot has been written, read back and validated against the intended epoch and record
  count.
* Readers ignore incomplete or CRC-corrupt tails: they retain the complete record prefix and mark
  the queue dirty so the next save republishes a full snapshot. A slot without a valid trailer is
  never treated as a committed snapshot.
* A save always targets the inactive slot; the previously committed slot is untouched. On boot the
  newest complete slot wins (highest epoch); if none is complete, the best partial prefix may be
  recovered; if nothing is recoverable the store starts empty.
* **Migration.** The pre-ADR fixed-size `om_store.bin` (`"OMSQ"` + fixed records) is still read
  once. The next successful save writes the new record slot and removes the legacy blob. No data
  is lost beyond corrupt tails.
* **Factory reset.** `Engine::factoryReset()` clears the in-RAM queue and removes both slots and
  the legacy blob. The next save writes an empty snapshot at the previous epoch + 1 to slot 0,
  so a failed remove cannot let a stale slot win on boot.

### 3.4.3 Fail-closed RNG

`hal::randomBytes` returns `bool`. Every security-critical use goes through
`om::secureRandom()`, which rejects a null callback, a `false` return, all-zero/all-ones output,
and (for outputs of four bytes or more) an all-identical block or a simple byte ramp. Rejected
bytes are wiped.

There is **no weaker production fallback**: identity generation, seed-at-rest sealing, DM/channel
nonce generation and resource sealing all abort on failure. In the engine, any RNG fault latches
`rngFaulted()`/`txBlocked()`, drops queued frames before the radio, refuses further origination and
relay, and queues an `Error` event with detail `rng_failed`. On a first boot a failed identity or
seed-sealing write leaves no usable identity and the firmware enters a fail-closed loop that
surfaces `identity_rng` over USB serial and the error indicator. Host tests inject failing,
all-zero, all-ones and ramp RNGs; production builds have no injectable fallback path.

### 3.4.4 Hardware QA still required

Host tests cover logic only. The following remain hardware gates (ADR-0017 §3/§4): power-loss
injection during sequence and store writes, measured flash wear/endurance for the chosen
filesystem and board, boot after an interrupted write, real-board boot on all four targets, and
physical RNG fault injection (nRF52 NRF_RNG/SoftDevice and ESP32 `esp_fill_random`). Factory reset
is exposed as `Engine::factoryReset()` because the v0.9 companion protocol has no factory-reset
command; wiring it to a product/UI reset action is a separate contract change. Android-side
ADR-0017 items are out of scope for this firmware change.

---

## 4. Protocol library notes

* **Frame codec exactly per PROTOCOL.md §4**: 240-byte MTU, 22-byte header,
  `version(3) | type(5)` and `ttl(4) | flags(4)`, big-endian `seq`. Bit 3 of the flag nibble is
  reserved and rejected on decode. Unknown frame types (11–31) are ignored, not errors.
* **AAD excludes the TTL nibble** (byte 1 high nibble zeroed) on sender and receiver, so relays
  can decrement TTL without breaking AEAD. Relays copy body and flags unchanged.
* **Sealed body** = `payload_flags(1) || msg_ref(4 BE) || [identity(72)] || nonce_prefix(12) ||
  ct || tag(16)`. `payload_flags` bit 0 is set whenever the 72-byte identity hint is included.
* **Announce is a fixed binary body** (`152 + name_len` bytes, not CBOR), signed over
  `"openmesh/v1/announce" || src(8) || seq(4 BE) || body_without_signature`. Offset 4 is reserved
  zero; hop count is derived as `8 − frame.ttl`. Relays never modify signed bytes.
* **Address class**: unicast node ids clear bit 7 of byte 0, channel ids set it. Relays store only
  unicast envelopes, never channel traffic.
* **Envelopes**: X25519 static DH + HKDF-SHA256 direct keys and per-channel HKDF keys;
  XChaCha20-Poly1305 with a 12-byte random nonce prefix and 12 zero bytes.
* **Resources**: sealed blob = `0x00 || nonce(12) || ciphertext || tag(16)`; manifest `sha256`
  covers the whole sealed blob; AAD is
  `"openmesh/v1/resource" || res_id || msg_id || total_len || chunk_bytes` (34 bytes).
  Chunk body = `flags(0) || msg_ref || res_id || chunk_index || slice`, `chunk_bytes = 180`.
* **Store-and-forward**: relays retain original frame bytes and replay with `ttl = default_ttl`
  (legal because TTL is outside the AAD); offer/want bodies are clear-text CBOR because a relay
  has no key material for the addressee. See "spec gaps" in §9.
* **Dedup**: fixed 2048-entry ring `(src, seq)` with 30 min TTL, no heap; app-layer
  `(src, msg_ref)` replay cache for store replays.
* **Duty cycle**: token bucket over transmitted airtime using the v0.5.0 legal maxima (10 % for
  EU868/EU433/AS923, unlimited where the region only has fair-use rules), with an optional
  override (`radio.duty_override`); LoRa airtime computed with the Semtech formula.

### Why a hand-rolled CBOR codec?

The payload schemas are a dozen small structs. A full CBOR library would add build surface and
heap use to every target; the codec in `om_cbor.cpp` is ~350 lines, allocation-free, emits the
same canonical form `serde`/`ciborium` produces (definite lengths, declaration-order keys,
minimal integers, omitted `None`s) and tolerates unknown keys on read as the spec requires.
`test_protocol.cpp` pins the byte layout and the vector replay re-encodes Rust-produced CBOR to
prove byte compatibility.

### Why Monocypher + a separate SHA-256?

Monocypher is small, auditable and dual-licensed BSD-2/CC0. **Important:** Monocypher's default
EdDSA uses BLAKE2b and is *not* wire-compatible with `ed25519-dalek`. The firmware therefore uses
Monocypher's optional `monocypher-ed25519` module (RFC 8032, SHA-512). SHA-256/HMAC/HKDF are
implemented in `om_sha256.c` because Monocypher does not ship SHA-256 and OMP/1 uses it for node
ids, channel ids, resource hashes and HKDF. Known-answer tests cover FIPS 180-4, RFC 4231,
RFC 5869 and RFC 8032.

### Key storage

The 32-byte master seed is generated from the hardware RNG on first boot and stored as
`XChaCha20-Poly1305(seed)` under a key derived from the MCU unique id (nRF52 `FICR.DEVICEID`,
ESP32 eFuse MAC). This protects against casual flash extraction; it is **not** protection against
an attacker with the physical device. A future version should use the nRF52 CryptoCell / ESP32
digital-signature peripheral or an external secure element.

---

## 5. Companion link (USB / BLE)

Both transports carry the same framing (`docs/architecture/COMPANION-API.md`): SLIP delimiters
(`0xC0`, `0xDB 0xDC`, `0xDB 0xDD`) around
`"OM" | type(u8) | len(u16 LE) | payload | crc16` (CRC-16/CCITT-FALSE over type+len+payload).
BLE uses Nordic-UART-like service characteristics and reassembles MTU fragments; the radio
accepts the same chunks over USB CDC and BLE.

Quick start with a serial terminal (or the bridge/web client):

```
app → radio  Hello{proto:1, app_version:"...", wants_events:true}
radio → app  HelloAck{proto:1, fw_version:"0.5.0", node_id:(8), max_frame:240,
                      caps:(u16), region:"EU868", profile:"MEDIUM_FAST"}
radio → app  Event{kind:"boot", detail:"0.5.0"}
radio → app  Rx{frame:(bytes), rssi:i16, snr:i16, link:"lora", at_ms:u64}
app → radio  Tx{frame:(one whole OMP frame ≤240 B)}
```

Configuration keys accepted through `ConfigSet` (one key/value per message):

| Key | Values | Notes |
| --- | --- | --- |
| `node.name` | string ≤32 | announce display name |
| `node.class` | `client` / `repeater` / `gateway` / `tracker` / `room_server` | reboot recommended |
| `radio.region` | `EU868`, `EU433`, `US915`, `AU915`, `IN865`, `KR920`, `AS923` | live retune |
| `radio.profile` | `MEDIUM_FAST`, `LONG_FAST`, `LONG_SLOW`, `SHORT_FAST`, `SHORT_TURBO` | rejected if `bw_khz > region.bw_khz` |
| `radio.tx_power` | `-9..30` dBm request | clamped to `min(region max, board PA cap)`; only exceeds the legal max when an override is active |
| `radio.duty_override` | `-1` = legal region duty, `0..100` % | token bucket re-configured live; `0` blocks all TX |
| `radio.frequency` | kHz, `0` = region centre | advanced/custom centre; out-of-radio-range rejected (150 000–960 000 kHz) |
| `radio.frequency` | kHz (advanced) | test networks only |
| `mesh.ttl` | `1..15` | default 5 |
| `mesh.store` | `0`/`1` | store-and-forward on relays |
| `mesh.store_capacity` | envelopes | compile-time capacity in v0.1 |
| `mesh.announce_interval` | seconds ≥300 | default 1800/3600 |
| `mesh.position_sharing` | `0`/`1` | GNSS boards only |
| `gps.enabled` | `0`/`1` | GNSS boards only |
| `ui.led` | `0`/`1` | master notification-light enable (default 1) |
| `ui.sound` | `0`/`1` | buzzer chirps; default `0` on every board — sound is opt-in until bench-verified (§3.2) |
| `ui.quiet` | `0`/`1` | silent mode: all light and sound off, pending patterns cleared |
| `ui.heartbeat` | `0`/`1` | idle heartbeat only; off by default on the solar boards |
| `pages.cache` | `0`/`1` | opt-in page cache (default `0`); rejected if the build has no cache capacity |
| `pages.max_bytes` | `0..compiled cap` | runtime quota in bytes; above the per-board cap is rejected, `0` disables; below one 2 KiB slot rounds up |
| `pages.ttl` | seconds `0..31536000` | optional age expiry on top of LRU (default `0` = LRU only; the age clock restarts at boot) |

The default channel (`OM_DEFAULT_CHANNEL_NAME`, default `openmesh-public`) is derived from a
well-known string and is **public by design**; it makes out-of-the-box mesh testing work. Add a
private channel PSK through the app for real traffic.

---

## 6. Power

Power budgets, solar sizing, antenna and enclosure guidance live in
`docs/hardware/boards.md` §4–5. Summary for v0.1 (receiver left on, estimates):

| Role | Average current | Notes |
| --- | --- | --- |
| Repeater (RAK / Seeed solar) | ~13–15 mA ⇒ 310–360 mAh/day | dominated by RX; TX duty ≤0.03 % |
| Tracker (T1000-E, GNSS duty) | ~13–16 mA | 700 mAh ≈ 2 days; deep sleep is M1 work |
| Tracker (Heltec, screen + ESP32) | ~75–95 mA | USB or large pack |

`hal::sleepMs()` uses RTC/WFE light sleep on nRF52 and ESP32 light sleep; **deep sleep between
tracker fixes is not implemented yet** (see §9). Repeaters are meant to be solar-powered.

---

## 7. Pin maps

Pin definitions are in `firmware/boards/<board>.cpp`, with a human-readable table and per-board
sources in `docs/hardware/boards.md` §2 and `NOTICE`. Board defaults (role, region, profile,
capabilities) live in the same files. If you port a new board: copy one board file, adjust pins,
select it in `platformio.ini`, add the board to `apps/flasher/boards.json` and `tools/flash`.

---

## 8. CI

`ci/build.yml` (copy to `.github/workflows/firmware.yml`) runs:

* `host-tests`: `ci/host_tests.sh` plus `pio test -e native` on Ubuntu (the script also compiles
  `om_pages.cpp` with `OM_PAGE_CACHE_BYTES=0` to prove the no-cache build);
* `build`: a PlatformIO matrix for the four board environments, uploading `.uf2`/`.bin`/`.hex`
  artifacts;
* release jobs can attach the artifacts as `openmesh-<board>.uf2` and
  `openmesh-heltec_tracker-full.bin`, which is exactly what `apps/flasher/boards.json` and
  `tools/flash/openmesh-flash` consume.

---


> **Verification status:** the portable protocol core is validated on host against all golden
> vectors (71 cases / 4 275 assertions) and the native PlatformIO env. All four hardware-target
> PlatformIO builds succeed locally (`t1000e`, `rak4631_solar`, `seeed_solar`, `heltec_tracker`);
> the four-board matrix in CI (`ci/build.yml`) is the required gate. Hardware bring-up remains a
> board-by-board gate; see §8.1 and §9.
## 8.1 First-article bring-up — T1000-E and RAK4631 (2026-11-26/27)

The T1000-E was the first physical board; the RAK4631 WisBlock 4631 followed. Both now compile,
flash, boot, answer the USB companion link and pass a two-node RF test in both directions on
their BLE-compiled-out images (`env:t1000e_usb`, `env:rak4631_usb`). Bring-up required these fixes
(all in-tree, so the board envs work from a clean PlatformIO install):

| Area | Fix |
| --- | --- |
| Toolchain | pin `toolchain-gccarmnoneeabi@1.100301.220327` (GCC 10.3): GCC 7.2's `arm_acle.h` is not C++17-safe; `build_unflags = -std=gnu++11` so the firmware's `-std=gnu++17` wins |
| CMSIS/TinyUSB | add `platformio/framework-cmsis` and `extra_scripts/openmesh_nrf52.py`, which adds the CMSIS include and the TinyUSB library include (`cores/nRF5/TinyUSB` is missing from the plain git framework checkout) |
| Framing | include `boards/*.cpp` in `build_src_filter`; `LED_BUILTIN` added to the variant headers |
| Link | add `-Wl,--wrap=malloc/free/realloc/calloc` (required by Adafruit FreeRTOS `heap_3`), and pin `tool-adafruit-nrfutil` / `tool-bossac-nordicnrf52` for the upload target |
| RadioLib 7 | nRF52 SPI pins via `SPI.setPins(miso, sck, mosi)` + `SPI.begin()`, and pass `SPIClass` by reference to `Module` |
| RadioLib 7 RX | poll the radio IRQ flags (`getIrqFlags`/`getPacketLength`/`readData`/`clearIrqFlags`): `PhysicalLayer::available()` is the direct-receive buffer and is always 0 in LoRa packet mode, so the original receive path never read a frame |
| LR1110 RF switch | the T1000-E sub-GHz antenna switch is driven by the LR1110's DIO5-DIO8; RadioLib `begin()` does not install the switch table, so the board-specific Meshtastic T1000-E table must be set via `setRfSwitchTable()` (see `src/hal/hal_radio.cpp`) |
| RAK startup | **do not** add `-Wl,--defsym=__StackSize=...`: it changes the symbol the Adafruit startup stack-fill loop uses while the linker keeps `__StackLimit`, so the fill runs past the end of RAM and the chip faults before `setup()` (the former 16 KiB "fix" was the RAK blocker; the 2 KiB linker stack is ISR/SoftDevice-only) |
| Runtime / sleep | `sleepMs()` calls `delay()` (TinyUSB CDC flush + `vTaskDelay`) instead of a busy loop, so the FreeRTOS tickless-idle low-power state is used; direct RTC1/WFE pokes remain forbidden (FreeRTOS/SoftDevice own the clock domain) |
| Companion stack | the Adafruit loop task runs with an 8 KiB stack (`-DLOOP_STACK_SZ=2048` in the board envs; the FreeRTOS default of 4 KiB overflowed in the handshake/BLE paths and reset the board — [QA report](../docs/research/hw-test-2026-12-16.md) §20.4); the companion chunk/SLIP/message buffers (≈7.7 KiB worst case) live in file-scope statics in `src/main.cpp`, not on that stack |
| Companion writes | USB CDC and Adafruit `BLEUart` writes can be short (`BLEUart` unbuffered TX sends one notification but reports full length); both transports chunk/retry with a bounded timeout so large replies (`HelloAck`, `Stats`) are never truncated |
| BLE name | advertised name starts with `OpenMesh` (`OpenMesh T1000-E`, `OpenMesh RAK4631 solar`): the Android app's BLE scan only lists radios with that prefix |
| BLE RX FIFO | `BLEUart` RX FIFO raised to 1 KiB (default 256 B could be read full while the loop queued replies, losing part of a SLIP frame); BLE write retries bounded to 500 ms so a stalled notify queue cannot starve `pollCompanion()` |
| SoftDevice for flash | with BLE compiled out the SoftDevice is still enabled (`OM_ENABLE_SOFTDEVICE=1` in the `*_usb` envs) because Adafruit `InternalFS` writes use `sd_flash_*` SVCs; `randomBytes()` then uses the SoftDevice RNG application API instead of the SD-owned `NRF_RNG` peripheral |
| USB/BLE | BLE + USB coexistence is fixed by ordering: enable the SoftDevice in `setup()` and start BLE advertising from `loop()` ~5 s after boot. Starting advertising during setup overlapped the TinyUSB/SoftDevice hand-off and radio bring-up and destabilised USB on both first articles. Verified: stable USB companion + host-visible advertising + RF two-node PASS on `t1000e` and `rak4631_solar` |
| RAM | 16 peers / 16 stored envelopes (the full 2048-entry dedup table is kept) to leave stack headroom next to S140 |
| Diagnostics | `[env:t1000e_probe]` (`firmware/probe/main.cpp`) is a USB-CDC + LED first-article probe; `[om]` serial markers and short settle delays in `setup()` keep the boot path observable |

Verified on hardware 2026-11-27: build, UF2 (`0xADA52840`) and nrfutil flashing on both boards,
boot, USB CDC enumeration, USB companion **Ping/Pong + HelloAck + Stats**, `radio=ok`, light sleep
(uptime and companion stay live), BLE + USB coexistence on the product images (0 USB disconnects
after boot, host scans see `OpenMesh T1000-E` / `OpenMesh RAK4631 solar`), a full BLE NUS companion
session from a host BLE client (Ping/Pong + HelloAck with node id/region/profile), the InternalFS
write path used by first-boot identity/store writes (`env:t1000e_fswrite` wrote and read back a
file), a full blank-board first boot with a regenerated persistent identity (`env:t1000e_fsformat`
erase → `env:t1000e` boot), and the two-node RF test
([`tools/two_node_test.py`](tools/two_node_test.py)) passing **A->B and B->A** with advancing
`tx_frames`/`airtime_ms`/`rx_frames` (EU868 / MEDIUM_FAST / 869525 kHz). BLE advertising works on
the RAK4631 (host scan sees `RAK WisBlock 4631 solar`), but BLE-on images are not yet viable wired
companion nodes.

Current board-by-board state, root causes, diagnostics and next steps are tracked in
[hardware bring-up status, 2026-11-27](../docs/hardware/bringup-status-2026-11-27.md). Not yet
verified: a BLE companion **session** (NUS Ping/Pong from a host; only advertising is proven),
sleep current and deep sleep, battery calibration, and the other two boards.

## 9. Known issues, limitations and spec gaps

These are tracked for v0.1.x/M1 and are worth reading before trusting the firmware in the field.

1. **Hardware builds and first article.** The host library/tests and **all four** board
   environments build locally (`t1000e`, `rak4631_solar`, `seeed_solar`, `heltec_tracker`). The
   T1000-E and RAK4631 boards boot, flash and pass the USB companion + BLE + two-node RF checks on
   their product images (§8.1); the other two boards (Seeed Solar Node P1, Heltec Wireless
   Tracker) still need first-article boot checks; GNSS bauds, ADC calibration and sleep current
   need hardware measurement.
2. **Deep sleep missing for trackers.** v0.1 keeps the receiver on continuously and uses light
   sleep only (nRF52: `delay()` + FreeRTOS tickless idle); battery life is therefore days, not
   months. The power table reflects that. The scheduler and `PowerPolicy` already emit low-power
   hints.
3. **Battery/ADC calibration.** OCV tables come from vendor variants; divider multipliers and the
   3.0 V/3.3 V ADC references differ per board and need bench calibration (±5–10 % likely).
4. **Spec gap — clear-text StoreOffer/StoreWant.** PROTOCOL.md §4.1 says clear bodies are only
   valid for announce/probe/probe-response, but §10 requires a relay with no key material for the
   addressee to send `StoreOffer`/`StoreWant`. The firmware sends them as clear-text CBOR and
   relays them like any other floodable frame. This needs a spec decision (e.g. an explicit
   exception) before v1.0.
5. **Spec arithmetic — resource AAD length.** PROTOCOL.md §9.1 says "(25 bytes)"; the formula
   `"openmesh/v1/resource" || res_id || msg_id || total_len || chunk_bytes` yields **34 bytes**
   (20-byte domain). The implementation and tests use 34; core-protocol confirmed this is the
   intended value.
6. **Spec ambiguity — telemetry in AppMessage.** `services.rs` has `MessageKind::Telemetry` but no
   `AppMessage.telemetry` field. The firmware encodes telemetry as an optional `telemetry` CGOR
   key (tolerated by serde) and documents it as provisional until the Rust schema settles.
7. **Positions to a channel rarely fit one frame.** A signed `GroupMessage` adds 100 bytes of
   overhead, so a position usually exceeds 218 bytes. v0.1 falls back to a direct AEAD message to
   a known gateway/repeater (which fits) instead of implementing chunked `long_text` resources for
   positions. Proper resource fallback is M1.
8. **Firmware resource reassembly is page-cache-only.** General `Resource` frames are still
   forwarded and surfaced to the companion app, which owns media reassembly/ARQ. The v0.9 page
   cache is the one exception: when enabled, it reassembles page-MIME resources that arrive on a
   public channel, verifies and decrypts them, and sends resource window/complete ACKs. Direct or
   private-channel resources are never reassembled or cached by the radio.
9. **Wall-clock timestamps** are boot-relative until the platform provides a real time source;
   GNSS date/time parsing is not wired into `setWallTime` yet. Companion/bridge-supplied
   timestamps are unaffected.
10. **BLE NUS API version.** nRF52 uses the Adafruit Bluefruit `BLEUart`; ESP32-S3 pins
    NimBLE-Arduino **1.4.3** (the 1.x callback API). Bumping NimBLE to 2.x requires adapting the
    server/characteristic callbacks in `src/hal/hal_companion.cpp`.
11. **Store queue flash wear.** The queue is persisted every 5 minutes when dirty (13.4 KiB
    rewrite). Repeaters with high envelope turnover may rewrite frequently; long-term this wants
    an append-only log with wear levelling. v0.1 documents the trade-off rather than solving it.
11a. **Page-cache flash wear is unmeasured.** A cached page block is written once (plus a small
    CRC-checked index when the entry set changes); hits never write. Repeated add/evict cycles,
    write amplification and endurance are hardware-QA items. v0.9 sets a size ceiling from the
    documented flash size only and makes no wear-cycle claim. Bridge-pushed *direct* public sites
    are also not cached: only public-channel page resources are admitted (v1.0 allowlist).
    Block admission is per verified resource, not yet gated on a cached manifest, so a public-
    channel sender can consume cache slots up to the quota/LRU bound; manifest-gated admission is
    a v1.0 hardening item.
12. **Regulatory override surfaces.** The firmware companion accepts override fields without the
    typed acknowledgement required by the bridge/CLI/UI (local physical-access trust boundary).
    The warning is surfaced as a serial log line, a companion `Event` and `Stats.override_active`;
    it is not carried in a `Telemetry` wire field because v0.5.0 makes no wire-schema change.
    `docs/hardware/boards.md` still carries the v0.1 region/power figures (owned by the docs
    workstream, outside this task's write scope).
13. **Vectors.** All published golden vectors pass in the host suite (7/7 files, including
    `seal.json` opened in both DM directions, channel sealing and a tampered-ciphertext reject;
    production sealing is covered by unit round-trips because fixed nonce prefixes are
    test-only). `vectors_are_current` in the Rust crate guards drift.

---

## 10. Troubleshooting

| Symptom | Likely cause | Fix |
| --- | --- | --- |
| Build fails resolving boards | Meshtastic platform fork not reachable | Check network/proxy; `pio pkg update`; see `platformio.ini` comments |
| `pio test -e native` says no compiler | No system gcc/g++ | Use `./ci/host_tests.sh` (zig fallback) or install a host compiler |
| No serial output | USB CDC not enumerated; monitor speed | `pio device monitor -b 115200`; try the bootloader/USB-JTAG port |
| Radio init error (`radio_error init`) | SPI pins/TCXO/RF-switch mismatch, missing power enable | Verify board build flag and `boards/<board>.cpp`; RAK4631 needs P1.05 high |
| Announce never heard | No antenna, region mismatch, channel PSK mismatch | Attach antenna; `radio.region` via companion; check `Stats` |
| Repeater drops frames | EU868/AS923 10 % duty budget exhausted | Expected under load; inspect `Stats.airtime_ms`/`budget_drops` |
| GPS no fix | GNSS rail off, wrong baud, indoor | Check `gps.enabled`, board GNSS pins, move outdoors |
| Companion Hello gets no reply | Wrong baud (USB CDC ignores baud but monitors), CRC/SLIP mismatch | Use the bridge/web client; verify CRC over type+len+payload |
| Store replay not delivered | Addressee unknown to relay or offer cadence not elapsed | Wait ≥5 min or trigger a fresh announce |
