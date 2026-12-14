# Hardware status indicators — firmware contract

**Status:** normative for the **unreleased working-tree change on top of v0.7.2**, awaiting human
review. It is not a release or a tag. · **Applies to:** `firmware/lib/openmesh/om_indicators.{h,cpp}`
(the Arduino-free state machine), `firmware/boards/board.h` and `firmware/src/` (board wiring, HAL
and main loop), the companion `ConfigSet`/`ConfigGet` UI keys and the versioned `om_cfg.bin` blob;
user-facing copy in [the help topic](../../content/help/hardware-indicators.md).
**Decision record:** [ADR 0018](../adr/0018-hardware-status-indicators.md).
**Related:** [board pin maps and capability matrix](../hardware/boards.md),
[firmware README](../../firmware/README.md), [COMPANION-API.md §4](../architecture/COMPANION-API.md).

> **No OMP/1 wire change.** This feature only drives local hardware and local configuration. There
> is no frame-format change, no `PROTO_VERSION` change, no golden-vector change and no companion
> schema change (see §15).

---

## 1. Goals and non-goals

**Goals**

* Give a person holding the board *local* feedback without a phone or laptop: is it booting, is it
  ready, did a message arrive, was it delivered, was the transmission refused, is the battery
  low, has it finished charging?
* One small, testable state machine that behaves the same on every board and is easy to reason
  about: **event in, fixed light/sound pattern out**.
* Respect the product requirement that **green is not the primary notification colour** (§6),
  while being honest that no board has an RGB indicator: the T1000-E has one physical indicator
  with separate red and green channels, the RAK4631 has separate green and blue LEDs, and two
  boards' LED colour is undocumented.
* Keep the radio loop responsive: never sleep, delay or bus-wait inside the indicator code.
* Give the user predictable switches: master light, master sound, a blunt quiet mode, and an idle
  heartbeat.

**Non-goals**

* No new event/telemetry protocol, no status frames, no wire-visible state.
* No attempt to change an LED's physical colour, and no RGB retrofit (§6–§7).
* No measured power claims. The firmware has no current sense for the LED or buzzer (§12).
* No per-event colour table: the notification channel is a fixed per-board choice (red on the
  T1000-E, blue on the RAK4631, the only modelled LED on the other two boards), so temporal
  patterns carry the meaning.
* No replacement for companion/app notifications; the pattern is redundant local feedback.

---

## 2. Event model

The indicator module is a small **non-blocking, allocation-free** state machine with no Arduino
includes. The caller injects monotonic milliseconds:

```cpp
void play(IndicatorEvent event, uint32_t now_ms);   // request a pattern
IndicatorOutput update(uint32_t now_ms);            // call every loop; returns outputs to apply
```

`update()` never delays, never reads a clock and never allocates. The HAL maps the abstract
`IndicatorOutput{light, sound}` to the board's notification LED and buzzer; a board without that
hardware never reports output (§5, §9).

**Event values** (`IndicatorEvent`): `Boot`, `Ready`, `LinkUp`, `CompanionConnected`,
`DirectMessage`, `ChannelMessage`, `Delivery`, `TxDenied`, `LowBattery`, `CriticalBattery`,
`ChargeComplete`, `ButtonPress`, `ButtonLongPress`, `Error` (plus the internal `None`). The pattern
each event plays is the normative table in §3.

### Event sources

| Event | Raised when |
| --- | --- |
| `Boot` | `setup()` starts |
| `Ready` | Node is configured/started and the radio is initialised |
| `LinkUp` | The first frame received from the radio (a non-empty read); also used for a received peer announce |
| `CompanionConnected` | Companion app `Hello` received over USB or BLE |
| `DirectMessage` | A decoded `AppMessage` addressed directly to this node |
| `ChannelMessage` | A decoded `AppMessage` addressed to a channel |
| `Delivery` | An ACK was received (or a store-and-forward envelope was replayed) |
| `TxDenied` | Duty-cycle budget drop, TX request refused, or radio TX failure |
| `LowBattery` | The engine's battery policy enters the low-battery state |
| `CriticalBattery` | The engine's battery policy enters the critical state |
| `ChargeComplete` | The board's charge-done status input is asserted — the battery has finished charging — on boards that model it (T1000-E P1.04 CHARGE_DONE). This is **not** a "charging started" event |
| `ButtonPress` | Short button press |
| `ButtonLongPress` | The existing 3 s press that forces an announce |
| `Error` | Radio/config/other error |

`Boot` is the only event that holds the light on indefinitely; every other event has a finite
pattern. An idle **heartbeat** (§8) is not an event and never preempts one.

---

## 3. Pattern table (normative)

Each event maps to a fixed sequence of on/off steps. A step may drive the notification light
(`L`) and a buzzer chirp (`S`); **the chirp duration equals the light-on duration of that step**.
A trailing `0` off-time means the pattern ends there. Values are milliseconds.

| Event | Priority | Steps: on ms / off ms (output) |
| --- | --- | --- |
| `Boot` | 0 | Light held **on continuously** (no sound) until another event — device-on indication during boot |
| `Ready` | 4 | 80/120 (L+S) → 80/0 (L) |
| `LinkUp` | 1 | 40/0 (L) |
| `CompanionConnected` | 3 | 120/120 (L) → 120/0 (L) |
| `DirectMessage` | 6 | 60/100 (L+S) → 60/100 (L+S) → 60/0 (L) |
| `ChannelMessage` | 5 | 60/100 (L+S) → 60/0 (L) |
| `Delivery` | 6 | 200/0 (L+S) |
| `TxDenied` | 8 | 40/80 (L+S) → 40/80 (L+S) → 40/80 (L+S) → 40/0 (L) |
| `LowBattery` | 7 | 200/200 (L+S) → 200/200 (L) → 200/0 (L) |
| `CriticalBattery` | 9 | 80/120 (L+S) → 80/120 (L+S) → 80/120 (L) → 80/120 (L) → 80/0 (L) |
| `ChargeComplete` | 3 | 60/120 (L+S) → 60/240 (L) → 60/0 (L) — battery-full indication |
| `ButtonPress` | 2 | 30/0 (L) |
| `ButtonLongPress` | 5 | 80/100 (L+S) → 80/0 (L) |
| `Error` | 8 | 200/200 (L+S) → 200/200 (L) → 200/200 (L) → 200/0 (L) |

The pattern table lives in `om_indicators.cpp`; this table is its normative description. A step
with `S` only produces sound on a board that has a buzzer (§5).

Consecutive patterns are separated by a **40 ms off gap** (`Indicators::kInterPatternGapMs`) when
the next one is started from the queue, so two patterns never merge into one visible pulse.

`Boot` is a **held** light, not a timed pattern: it stays on until `Ready` or another event takes
over. The module is initialised before the persisted configuration is loaded, but `Boot` is only
requested **after** the config is applied, so a saved `ui.quiet=1` suppresses the boot light. There
is no "device off" indication. None of the four boards exposes a firmware-controlled power latch,
and once the MCU is off the LED is off with it, so the firmware can only show **device on**
(`Boot`); an unlit board means no power, no indicator hardware, or a persisted quiet setting —
never a "powered off" pattern.

---

## 4. Scheduling: priority, queue and cooldowns

**Priority** (higher number preempts the pattern currently playing):

| Priority | Event(s) |
| --- | --- |
| 0 | `Boot` |
| 1 | `LinkUp` |
| 2 | `ButtonPress` |
| 3 | `CompanionConnected`, `ChargeComplete` |
| 4 | `Ready` |
| 5 | `ChannelMessage`, `ButtonLongPress` |
| 6 | `DirectMessage`, `Delivery` |
| 7 | `LowBattery` |
| 8 | `TxDenied`, `Error` |
| 9 | `CriticalBattery` |

* **Preemption:** a higher-priority event interrupts the active pattern immediately; the
  interrupted pattern is discarded, not resumed.
* **Queueing:** equal- or lower-priority events wait in a FIFO queue of **capacity 4**. When the
  queue is full the **newest** event is dropped (the oldest queued feedback is kept). Queued
  patterns play with the 40 ms off gap from §3 between them.
* **Duplicate suppression:** if an event of the same kind is already waiting in the queue, the
  new request is ignored instead of being queued again, so a repeated event can never occupy more
  than one queue slot. (This is queue-level deduplication only; it does not deduplicate the event
  sources themselves or suppress a different event.)
* **Staleness:** a queued event older than **5000 ms** is discarded when its turn comes, so a burst
  of messages cannot replay minutes later. `CriticalBattery` is **never** discarded for age.
* **Per-event cooldowns** suppress repeats of the same event:

| Event | Cooldown (ms) |
| --- | --- |
| `Ready` | 1000 |
| `LinkUp` | 30000 |
| `CompanionConnected` | 1000 |
| `DirectMessage` | 800 |
| `ChannelMessage` | 800 |
| `Delivery` | 1000 |
| `TxDenied` | 2000 |
| `LowBattery` | 30000 |
| `CriticalBattery` | 30000 |
| `ChargeComplete` | 60000 |
| `ButtonPress` | 100 |
| `ButtonLongPress` | 1000 |
| `Error` | 5000 |
| `Boot` | none |

A request that is suppressed by quiet mode, a missing output, or a cooldown is simply ignored;
suppression never queues anything.

---

## 5. Board capability matrix

The single source of truth for pins is `firmware/boards/board.h`; the human-readable pin tables and
per-board sources are in [boards.md §2](../hardware/boards.md). The firmware cannot invent
hardware: a board without a notification LED, buzzer or charge-done input simply behaves as "no
indicator" for that output.

| Board | Notification LED | Colour | Other LED | Buzzer | Charge-done sense | Indicator defaults |
| --- | --- | --- | --- | --- | --- | --- |
| `t1000e` (Seeed SenseCAP T1000-E) | P0.03 | red | P0.24 green (defined, kept off) | P1.05 enable + P0.25 tone (vendor variant; the enable is the pin documented in boards.md) | yes, charge-done P1.04 (CHARGE_DONE) | `ui.sound=0`, `ui.heartbeat=1` |
| `rak4631_solar` (RAK WisBlock 4631) | P1.04 | blue | P1.03 green (not used for notifications) | P0.21 (optional RAK18001) | no | `ui.sound=0`, `ui.heartbeat=0` |
| `seeed_solar` (Seeed SenseCAP Solar Node P1) | P0.19 (Arduino D12) | not documented | P0.15 (Arduino D11 user LED, not modelled) | none | no | `ui.sound=0`, `ui.heartbeat=0` |
| `heltec_tracker` (Heltec Wireless Tracker) | GPIO18 | not documented | none modelled | none | no | `ui.sound=0`, `ui.heartbeat=1` |

**Buttons:** `t1000e` P0.06, `rak4631_solar` P0.09, `seeed_solar` D13,
`heltec_tracker` GPIO0 (BOOT).

Notes:

* A board with no notification LED, no buzzer and no button still compiles and reports no output;
  the indicator state machine behaves as "no indicator".
* "Charge-done sense: no" means the `ChargeComplete` event has no source on that board, so no
  battery-full pattern is ever shown — not that charging itself is unsupported.
* The T1000-E also exposes **P1.03** (`CHARGE_STA`, the actual charging state) in the vendor
  variant. It is **not modelled** yet because its polarity is bench-unverified; only P1.04
  (`CHARGE_DONE`, charge complete / battery full) is used, and the firmware does **not** claim to
  detect the start of charging.
* The buzzer column records *wiring*, not verified acoustics: the T1000-E part is unverified on
  hardware, and the RAK18001 is optional and may not be fitted (§7).
* The firmware **never claims to change an LED's colour**: each colour channel is a hardware fact
  and the board table selects which channel carries notifications (red on T1000-E, blue on
  RAK4631; the two undocumented boards have one modelled LED each). The T1000-E's single physical indicator
  has exactly two channels, green (P0.24, kept off) and red (P0.03); it has **no blue channel** and
  is **not RGB**.

---

## 6. Colour policy: green is not the notification colour

**Product requirement:** green must not be the primary notification colour. A constant green
"power" light is easy to mistake for "everything is fine", and green is the hardest colour for the
most common colour-vision deficiencies to distinguish from red.

**Hardware truth:** a colour channel's colour is fixed in the hardware; firmware selects *which*
channel to drive, it cannot invent a colour the board does not have and it cannot make one channel
show two colours.

* **RAK4631** has a green LED (P1.03) and a separate blue LED (P1.04). Notifications use the
  **blue** LED (P1.04); the green LED (P1.03) is left off.
* **T1000-E** has **one physical indicator with two GPIO channels**: green on P0.24
  (`LED_GREEN 24`) and red on P0.03 (`LED_RED 3`). Notifications use the **red** channel; the green
  channel is left off (§5). There is **no blue channel** — Seeed's variant defines `LED_BLUE` as
  "No connection" — and the part is **not RGB**: it is one indicator that can be lit red or green,
  not a colour-mixing LED. The stock Seeed firmware uses those channels for charge indication; the
  channel choice here is a firmware constant, not a per-event palette.
* **Seeed Solar P1** (P0.19, Arduino D12 "Breathing LED") and **Heltec Tracker** (GPIO18) have a
  single notification LED whose colour the documented board sources do not specify. The P1 also
  exposes P0.15 (Arduino D11 "User LED"), which is not modelled.

Sources for the T1000-E channel mapping are Seeed's T1000-E Arduino core variant (`LED_RED (3)`,
`LED_GREEN (24)`, `LED_BLUE (PINS_COUNT) // No connection`) and its open-source LoRaWAN firmware
configuration (`USER_LED_G 24`, `USER_LED_R 3`), linked in
[boards.md §2.1](../hardware/boards.md).

On every board the meaning is carried by **temporal patterns** — pulse counts and pulse lengths
(§3) — never by colour alone; colour only avoids the misleading green. If a board ever offers an
RGB indicator, the acceptable notification palette is **amber, blue, white or red**; green stays
out of the notification role.

**Accessibility:** colour alone is never the only carrier of meaning. Pattern plus the companion
app's events and notifications carry the information, so the patterns remain readable without
relying on colour. This document does **not** claim colour-blindness is "solved"; it claims the
indicator does not depend on colour.

**Do not pretend:** the firmware will not invent an RGB part, claim a blue channel the T1000-E
does not have, or document a colour the hardware cannot show. The per-board channel limits are
recorded here instead.

---

## 7. Hardware limits and what is not verified

* **Fixed LED channels, no RGB.** See §6. The T1000-E's single indicator exposes red and green
  channels (the firmware drives red and keeps green off); the RAK4631 has separate green and blue
  LEDs (the firmware drives blue); the two boards whose LED colour is undocumented carry meaning in
  patterns only.
* **T1000-E buzzer.** The vendor variant defines a buzzer enable rail (P1.05, asserted high at
  init) and a PWM tone output (P0.25). The firmware drives the enable and the tone line as
  **on/off chirps**; it does not implement a musical PWM waveform. Whether the fitted buzzer is
  **active** (audible with a steady DC level) or **passive** (needs a PWM tone) is **unverified on
  hardware** — treat sound on this board as best-effort until hardware QA.
* **RAK4631 buzzer.** P0.21 is the optional RAK18001 buzzer module; sound is **off by default on
  every board** (`ui.sound=0`) until the buzzer is bench-verified, and an owner who fits the
  module opts in with `ui.sound=1`. Boards without the module produce no audible output; the
  setting has no error path.
* **No charge-done sense** on RAK4631, Seeed Solar P1 and Heltec Tracker; `ChargeComplete` has no
  source there. On the T1000-E, P1.04 (`CHARGE_DONE`, charge complete) is modelled while P1.03
  (`CHARGE_STA`, actual charging state) is not — its polarity is bench-unverified — so the
  firmware does not claim to detect when charging starts.
* **No sensor for LED current, brightness or acoustic level.** No brightness/current figures are
  stated anywhere in this design; see [boards.md §4](../hardware/boards.md) for the (estimated)
  board power budgets, which do not include measured indicator measurements.

---

## 8. Idle heartbeat

When the heartbeat is enabled (`ui.heartbeat=1`) and the node is idle, the module plays a **10 ms
light flash every 10000 ms** as a liveness indication. The heartbeat:

* never plays while an event pattern is active (it is not queued and does not preempt);
* is light-only (never sound);
* is disabled by default on both solar boards (§5, §10) because a solar node should not sit in a
  permanent blink;
* is removed entirely by quiet mode and by `ui.led=0`.

---

## 9. Quiet and output-enable semantics

Four configuration values shape the output (keys and defaults in §10):

| Switch | Effect |
| --- | --- |
| `ui.quiet=1` | **Silent mode:** suppresses **all** light and sound — including boot, ready, button and error patterns — and clears pending patterns. A blunt, predictable "no notifications" switch. |
| `ui.led=0` | Disables light output only; sound can still play. |
| `ui.sound=0` | Disables buzzer output only; light can still play. |
| `ui.heartbeat=0` | Disables **only** the idle heartbeat; event patterns still play. |

* `ui.quiet` **overrides** `ui.led` and `ui.sound`; with quiet on, nothing is emitted whatever the
  other switches say.
* Sound is never played on a board without a buzzer; light is never driven on a board without a
  notification LED. The firmware does not error when a switch asks for missing hardware.
* A board with neither an LED nor a buzzer compiles and behaves as "no indicator" (§5).
* Enabling quiet at runtime takes effect immediately and drops whatever was playing or queued.
  Disabling quiet resumes event patterns (and the heartbeat, if enabled); nothing is replayed.
* The `Boot` indication is requested **after** the persisted configuration is loaded, so a saved
  `ui.quiet=1` suppresses it. A silent node therefore boots dark by design; it is not a fault.

---

## 10. Configuration keys and persistence

The keys live in the engine config path and are read/written through the companion's generic
key/value `ConfigGet`/`ConfigSet` messages; they are persisted in the versioned `om_cfg.bin` blob.

| Key | Values | Default | Notes |
| --- | --- | --- | --- |
| `ui.led` | `0`/`1` | `1` | Master light enable |
| `ui.sound` | `0`/`1` | `0` on every board | Buzzer chirps. Sound is **opt-in until the buzzer is bench-verified**, so it is off by default even on boards with a documented buzzer; accepted but no effect on boards without one |
| `ui.quiet` | `0`/`1` | `0` | Silent mode: light **and** sound off, pending patterns cleared |
| `ui.heartbeat` | `0`/`1` | `1` on `t1000e` and `heltec_tracker` (non-solar); `0` on `rak4631_solar` and `seeed_solar` | Idle heartbeat only; solar boards must not sit in a permanent heartbeat by default |

### Persisted blob `om_cfg.bin`, version 4

* v4 adds **one UI flags byte** after the v3 `mesh.relay` byte and before the CRC32:
  `bit0 = ui.led`, `bit1 = ui.sound`, `bit2 = ui.quiet`, `bit3 = ui.heartbeat` (bits 4–7 reserved
  zero).
* The loader accepts **90-byte v2**, **91-byte v3** and **92-byte v4** files — total file bytes
  including the 4-byte CRC32, i.e. **86/87/88-byte bodies**. A v2 or v3 blob is migrated forward
  and the UI keys keep their **board defaults** until the user changes them.
* The in-tree loader has only ever accepted v2 and v3; **v1 is not supported and is not claimed**
  here.
* A missing or corrupt file still falls back to board defaults, as before.

### Companion capacity

The companion `Config` message is unchanged: the same generic CBOR entries array, no schema or
wire change. The firmware's internal decode capacity for Config entries is raised **12 → 15** so
a response can carry the full 15-key set. There is no OMP/1 wire change and no
golden-vector/protocol change.

---

## 11. Integration points and ownership

* **`firmware/lib/openmesh/om_indicators.{h,cpp}`** — the state machine. Portable C++17, no Arduino
  includes, no heap, no clock calls; all time is injected by the caller.
* **`firmware/boards/board.h`** — the per-board capability table (`UxPins`: notification LED,
  colour, optional second LED, buzzer pins, button; `charge_status`). Board `.cpp` files copy this
  table at boot instead of repeating pins. Sources are cited in `NOTICE` and
  [boards.md §2](../hardware/boards.md).
* **`firmware/src/hal/`** — maps the abstract `IndicatorOutput{light, sound}` to GPIO. The optional
  buzzer enable rail is asserted once during indicator init and left enabled; the tone pin is
  switched for each chirp.
* **`firmware/src/main.cpp`** — owns the one `Indicators` instance, translates engine/companion
  events to `IndicatorEvent`, calls `update(now_ms)` every loop iteration and applies the returned
  output. It also raises `ButtonPress`/`ButtonLongPress` from the existing 3 s button handling.
* **Ownership rule:** once the indicator module is initialised it is the **single owner of the
  notification LED and buzzer**. Other firmware code requests an event instead of driving those
  pins directly (first-article probe builds, which run without the engine, are the exception).
* **Config path:** the four `ui.*` keys are parsed in the companion config handling, applied with
  `setPolicy()` and persisted in the v4 blob (§10). The defaults are set by the board bootstrap:
  `ui.led=1`, `ui.quiet=0`, `ui.sound=0` on every board (opt-in), and `ui.heartbeat` following the
  solar/non-solar split. A v2/v3 blob therefore inherits the board's bootstrap defaults.

---

## 12. Power policy

* Patterns are **short and non-blocking**; nothing in the indicator path ever sleeps, delays or
  busy-waits, so the radio loop keeps running while a pattern plays.
* The idle heartbeat is **off by default on both solar boards** (`rak4631_solar`, `seeed_solar`)
  and on by default on the non-solar `t1000e` and `heltec_tracker`.
* Quiet mode removes **all** indicator load (and clears pending patterns).
* **No measured figures are claimed.** As an estimate with its basis: a 10 ms flash every 10 s is
  a tiny duty cycle relative to keeping the receiver on continuously, and the buzzer only runs for
  the on-time of a chirp; the exact LED/buzzer current has **not been measured** on hardware. Any
  future number in this document must be labelled as measured, with the board and conditions.

---

## 13. Degradation and failure behaviour

* **No notification LED / no buzzer / no button:** the module compiles and reports no output for
  the missing part. Other outputs in the same pattern still play (e.g. light without sound).
* **No charge-done sense:** `ChargeComplete` is never raised; no battery-full pattern.
* **Quiet or disabled output:** requests are ignored and pending patterns cleared; there is no
  error event, no log spam and no companion error.
* **Boot pattern** holds the light on until another event; if the firmware never reaches `Ready`
  the light stays on, which is the intended "still booting" indication. It is requested only after
  the persisted config is loaded, so a saved `ui.quiet=1` suppresses it (a silent node boots
  dark).
* **An unlit board is not a pattern.** The firmware has no power latch and cannot signal "device
  off"; when the MCU is off the LED is off with it (§3).
* **Radio/config error:** raises `Error` (priority 8) so the local user sees that the node needs
  attention even with no app attached.
* **Indicator failure must not break the engine:** the indicator path is best-effort and never
  blocks, retries indefinitely or affects frame handling.

---

## 14. Test coverage

The firmware change (owned by the firmware workstream) covers the following in
`firmware/test/test_protocol/`; this list is the coverage contract, not a count. It is deliberately
split into what the host suite asserts and what remains manual.

**Covered by host tests**

* Event → pattern **pulse counts** for every event in §3, plus the exact `Boot` hold and `Ready`
  step timing/gap (the other patterns are asserted by pulse count and light/sound split, not by
  every step's milliseconds).
* Priority preemption and equal/lower-priority queueing; the 5000 ms queued-event staleness drop.
* FIFO queue capacity 4 with newest-dropped, and per-event cooldowns (added with this change).
* Heartbeat gating: only when enabled, idle and not preempted; light-only; 10 ms/10000 ms.
* Quiet/led/sound/heartbeat combinations, including quiet clearing pending patterns and quiet
  overriding both outputs.
* Board capability matrix: light-only, sound-only, neither (no-op) and charge-done gating.
* Config persistence `om_cfg.bin`: v3/v4 load and v3→v4 migration, v4 UI flags round-trip, board
  defaults for a migrated blob, and a v2 load case (added with this change).
* The board capability table (`board.h`) values for all four boards.
* No wire change: the existing golden-vector replay still passes unchanged.

**Manual verification / known gaps**

* **Per-event millisecond timing.** The suite asserts pulse counts and the `Ready`/`Boot` timing,
  not every step duration of every pattern; the normative table in §3 remains the contract.
* **`CriticalBattery` staleness exception.** The code intentionally keeps `CriticalBattery` past
  the 5000 ms age limit; this is verified by inspection, not by a dedicated host test.
* **Full 15-entry companion `Config` codec round-trip.** The host test checks the response entry
  count/shape and the four `ui.*` values; a full encode/decode of all 15 entries through the
  companion codec is manual verification.
* **Corrupt/truncated `om_cfg.bin` fallback.** The loader checks magic, version, minimum length
  and CRC32 and falls back to board defaults; no dedicated corrupt-blob host test is claimed here,
  so this remains a manual/review check.

Hardware QA (human, radios required) remains a gate for audible output, real LED visibility,
button feel and current draw; host tests cannot verify acoustics, brightness or the physical
button.

---

## 15. Compatibility

* **No OMP/1 wire change:** no frame field, no `PROTO_VERSION` bump, no golden-vector/protocol
  change, no `protocol/vectors/` edit.
* **No companion schema change:** `ConfigGet`/`ConfigSet` stay generic key/value with the same
  CBOR entries array. Only the firmware's internal decode capacity grows 12 → 15 (§10).
* **No new dependency:** the feature uses the existing firmware and HAL only; nothing is added
  to the build.
* **Local storage only:** the v4 `om_cfg.bin` layout is a device-local format; v2/v3 blobs keep
  loading and inherit board defaults for the new keys.
* **User-facing copy:** [Lights, sounds and button feedback](../../content/help/hardware-indicators.md)
  explains the same behaviour without protocol jargon.
* **Version status:** this is an unreleased working-tree change on top of **v0.7.2**; the firmware
  version string is unchanged and no tag/release is cut for it.
