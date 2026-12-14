# ADR 0018 — Hardware status indicators (light, sound, button feedback)

* **Status:** **proposed** — implemented in the working tree on top of **v0.7.2**, awaiting human
  review. No release or tag is cut for it; the firmware version string stays `0.7.2`.
* **Date:** 2026-12-13
* **Decision record:** MADR-style; the implementation contract is
  [indicators.md](../design/indicators.md). Referenced from
  [boards.md §2](../hardware/boards.md), the [firmware README](../../firmware/README.md),
  [COMPANION-API.md §4](../architecture/COMPANION-API.md) and the help topic
  [Lights, sounds and button feedback](../../content/help/hardware-indicators.md).
* **Related:** [ADR 0005](0005-companion-radio-architecture.md) (companion radio boundary),
  [ADR 0010](0010-ai-native-and-beginner-ux.md) (beginner UX and accessibility).

## 1. Context

An OpenMesh radio currently gives almost no local feedback. The only pre-change LED behaviour is a
20 ms flash after traffic plus a slow idle blink every 5 s — a liveness hint, not a status model.
A person flashing or carrying a T1000-E or RAK4631 cannot tell from the device whether it booted,
found the mesh, received a message, delivered it, had a transmission refused by the duty-cycle
budget, or is low on battery; all of that needs the companion app. Users coming from Meshtastic
expect visible light/sound/battery feedback on the device itself, and a board on a shelf or in a
pocket is often used without a phone attached.

The hardware makes any "colour" feature hard to promise:

| Board | LED(s) | Buzzer | Charge-done sense |
| --- | --- | --- | --- |
| T1000-E | one physical indicator, two GPIO channels: red (P0.03) used for notifications, green (P0.24) kept off; no blue channel, not RGB | enable P1.05 + PWM tone P0.25 (vendor variant) | yes, P1.04 CHARGE_DONE (charge complete / battery full); P1.03 CHARGE_STA is not modelled — polarity bench-unverified |
| RAK4631 solar | green (P1.03) **and** blue (P1.04) | optional RAK18001 on P0.21 | no |
| Seeed Solar P1 | single LED (P0.19 = Arduino D12 "Breathing LED"), colour not documented; P0.15 (D11 "User LED") not modelled | none | no |
| Heltec Tracker | single LED (GPIO18), colour not documented | none | no |

Pin and LED-channel sources (Seeed's T1000-E Arduino core variant and LoRaWAN firmware config) are
linked in [boards.md §2.1](../hardware/boards.md).

The product requirement is that **green must not be the primary notification colour** — a steady
green light reads as "everything is fine" and is hard to distinguish from red for common
colour-vision deficiencies. A colour channel's colour is fixed in the hardware. On the T1000-E one
physical indicator has red (P0.03) and green (P0.24) drive channels, so the firmware selects red;
there is no blue channel and the part is not RGB. The repository will not invent an RGB part that
the boards do not have.

## 2. Decision

1. **One non-blocking, allocation-free event → pattern state machine**
   (`firmware/lib/openmesh/om_indicators.{h,cpp}`, Arduino-free). The caller injects monotonic
   milliseconds; the module never delays, sleeps or reads a clock. Each of the 14 indicator events
   maps to a fixed sequence of on/off steps; a step can drive the notification light and a buzzer
   chirp whose duration equals that step's light-on time. Queued patterns are separated by a 40 ms
   off gap; `Boot` holds the light on until another event and is not a timed pattern. The firmware
   cannot signal "device off" (no board has a firmware-controlled power latch, and the LED is off
   when the MCU is off), so only device-on is shown. The normative table is
   [indicators.md §3](../design/indicators.md).
2. **Per-board capability gating.** `firmware/boards/board.h` is the single source of truth for
   the notification LED (and optional second LED), buzzer pins and charge-done status input; board
   files copy it at boot. A board without the hardware compiles and behaves as "no indicator" for
   that output. Pins and defaults are tabulated in [boards.md §2.5](../hardware/boards.md).
3. **Colour policy.** Green is never the notification colour. The T1000-E's single physical
   indicator has red (P0.03) and green (P0.24) channels: notifications use **red** and green is
   kept off; the part has no blue channel and is not RGB. The RAK4631 uses its **blue** LED
   (P1.04) for notifications and leaves the green LED (P1.03) off. On the boards whose LED colour
   is undocumented (Seeed Solar P1, Heltec Tracker) the meaning is carried by **temporal
   patterns** — pulse counts and lengths — never by colour alone. If a board ever offers an RGB indicator, the preferred notification
   palette is **amber, blue, white or red**. Colour alone is never the only carrier of meaning:
   the companion app's events and notifications carry the same information, so the patterns are
   readable without colour. This does not claim colour-blindness is solved, and it does not
   pretend to change a colour channel the hardware does not have.
4. **Event selection.** `Boot`, `Ready`, `LinkUp`, `CompanionConnected`, `DirectMessage`,
   `ChannelMessage`, `Delivery`, `TxDenied`, `LowBattery`, `CriticalBattery`, `ChargeComplete`,
   `ButtonPress`, `ButtonLongPress`, `Error` — sourced from setup, the engine, the companion
   handshake, the battery policy and the existing 3 s button handling. `ChargeComplete` is the
   T1000-E's charge-done (P1.04 CHARGE_DONE, battery full) event, not the start of charging.
   Higher priority preempts;
   equal/lower priority queues (FIFO 4, newest dropped, stale entries > 5000 ms discarded except
   `CriticalBattery`); per-event cooldowns suppress repeats. An idle 10 ms flash every 10000 ms is
   available as a heartbeat.
5. **Four configuration keys** on the existing generic companion key/value path:
   `ui.led` (default 1), `ui.sound` (default **0 on every board**: sound is opt-in until the
   buzzer is bench-verified, so solar nodes stay muted and the optional RAK18001 is opt-in),
   `ui.quiet` (default 0) and `ui.heartbeat` (1 on the non-solar T1000-E and Heltec Tracker, 0 on
   the two solar boards). No new message type and no schema change.
6. **Persisted blob v4.** `om_cfg.bin` gains one UI flags byte (bit0 `ui.led`, bit1 `ui.sound`,
   bit2 `ui.quiet`, bit3 `ui.heartbeat`) after the v3 `mesh.relay` byte and before the CRC32. The
   loader accepts **90-byte v2, 91-byte v3 and 92-byte v4 files** (total file bytes including the
   4-byte CRC32; bodies are 86/87/88 bytes), so existing v2/v3 configs survive and the UI keys
   keep their board defaults until changed. v1 is not supported and is not claimed.
7. **Quiet semantics.** `ui.quiet=1` is a blunt, predictable "no notifications" switch: it
   suppresses all light and sound (including boot/ready/button/error) and clears pending patterns.
   The boot indication is requested only after the persisted config is loaded, so a saved quiet
   setting keeps the node dark at boot. `ui.led=0` and `ui.sound=0` disable their output only;
   quiet overrides both. `ui.heartbeat=0` disables only the idle heartbeat, not event patterns.
8. **Power defaults.** Patterns are short and do not block the radio loop; the heartbeat is off by
   default on both solar boards, and quiet mode removes all indicator load. No measured
   current/brightness figures are claimed; any estimate is labelled as such (§4).
9. **Companion capacity only.** The internal Config decode capacity rises 12 → 15 so a
   `ConfigGet` response can carry the implemented 15-key set. The companion `Config` message,
   OMP/1 and the golden vectors are unchanged.
10. **No protocol, dependency or vector change.** There is **no OMP/1 wire change**, **no new
    dependency**, no `PROTO_VERSION` bump and **no `protocol/vectors/` or protocol-spec edit**.
    Everything is local hardware plus local configuration.

## 3. Alternatives considered

| Option | Why not |
| --- | --- |
| **Always-on LED** (one LED on whenever the node is powered) | No information beyond "power is connected", wastes power, and a steady green light directly contradicts the requirement that green must not be the notification colour. |
| **Colour-only indicators** (green = OK, red = error, etc.) | Impossible with the modelled hardware: the T1000-E indicator has only red and green channels (no blue, not RGB), the RAK4631 has separate green and blue LEDs, and two boards' LED colours are undocumented. Also fails the accessibility requirement that colour must never be the only carrier of meaning. |
| **RGB LED retrofit** | Not present on any reference board; adding one would change the hardware BOM, enclosure and power budget and cannot be done in firmware. Documenting a colour capability the boards do not have would be fabricated. |
| **Blocking `delay()`-based beeps and blinks** | Blocks the radio/companion loop for the duration of every pattern, risking dropped frames and missed companion reads; contradicts the non-blocking architecture and is hard to test on a host. |
| **Per-board ad-hoc LED code** | Duplicates the pattern logic four times, drifts between boards, and makes priorities, quiet mode and persistence inconsistent. One capability-gated state machine is smaller and host-testable. |
| **No local feedback at all** | Leaves the most-requested Meshtastic-like expectation unimplemented and keeps every status behind the companion app, which is not always attached. |
| **Add a status/telemetry wire message** | Would need a `PROTOCOL.md` change, new vectors and a `PROTO_VERSION` migration for information the device can show locally; rejected as protocol churn for a local-only feature. |

## 4. Consequences

**Positive**

* A radio used without a phone now shows boot/ready/link/message/delivery/denied/battery state
  locally, with one consistent behaviour across all four boards.
* The pattern model is small, allocation-free, host-testable and independent of Arduino; priorities,
  queue and cooldowns are defined in one normative table.
* The colour requirement is honoured where the hardware allows it (red on the T1000-E, blue on
  the RAK4631) and honestly documented where it does not (pattern-only on the two undocumented
  boards), without fabricating RGB hardware.
* Existing v2/v3 config blobs keep working; the four new keys inherit board defaults.

**Negative / risks**

* **Hardware limits.** The T1000-E has one physical indicator with only red (P0.03) and green
  (P0.24) channels — no blue, not RGB — so red notifications are a firmware choice on that one
  part, not a general colour palette; Seeed Solar P1 and Heltec Tracker LED colours are
  undocumented. The pattern, not the colour, carries meaning.
* **Buzzer uncertainty.** The T1000-E buzzer is driven as an on/off chirp over the vendor enable +
  tone lines; whether the fitted part is **active** (audible with a steady DC level) or **passive**
  (needs a PWM tone) is unverified on hardware, so T1000-E sound is best-effort until hardware QA.
  The RAK4631 buzzer module is optional and silent if not fitted.
* **Pattern legibility.** Short flashes on cheap LEDs are easy to miss in sunlight and hard to
  count at range; the app remains the authoritative surface, and the heartbeat is a compromise
  between "is it alive?" and solar power.
* **Power figures unmeasured.** LED/buzzer current is not measured, so the design cannot state a
  battery-cost number; only the structural argument (short duty cycle, heartbeat off on solar) is
  claimed.
* **More settings.** Four new keys (plus a v4 blob) add a little configuration surface and one
  more persisted format to keep compatible.
* **No wire change, no new dependency, no vector edits.** Nothing here is visible to peers or to
  the protocol; a companion app that ignores the `ui.*` keys is unaffected. The change uses only
  existing code and adds no third-party dependency.

## 5. Validation plan

* **Host tests** (`firmware/test/test_protocol/`, run by `./ci/host_tests.sh` and
  `pio test -e native`): event → pattern **pulse counts** (plus exact `Boot`/`Ready` step timing),
  priority preemption, the FIFO queue bound and the staleness drop, the duplicate-queue
  suppression rule, per-event cooldowns, heartbeat gating, quiet/led/sound combinations, board
  capability gating (light-only, sound-only, neither, charge-done sense), v2/v3/v4 blob load and
  v3/v2→v4 migration with board defaults, ConfigGet/ConfigSet round-trip for the four `ui.*` keys,
  and an unchanged golden-vector replay.
* **Manual verification gaps:** per-event millisecond timing beyond `Boot`/`Ready`, the
  `CriticalBattery` staleness exception (code-only, verified by inspection), a full 15-entry
  companion `Config` codec round-trip, and corrupt/truncated `om_cfg.bin` fallback are **not**
  dedicated host tests; they are review/manual checks, not claimed coverage.
* **Builds:** all four board environments build locally (`pio run -e t1000e`,
  `-e rak4631_solar`, `-e seeed_solar`, `-e heltec_tracker`); the four-board matrix also runs in
  CI (`firmware/ci/build.yml`). Board bring-up on real hardware remains a separate human gate
  (see the following bullet).
* **Hardware QA gap:** host tests cannot verify audible output, real LED visibility, button feel
  or current draw. These remain a human hardware gate, especially the T1000-E buzzer and pattern
  legibility. Exact LED/buzzer current is **not measured**; no numbers are quoted.
* **Docs/content gates:** `python3 scripts/check_docs.py` and `python3 scripts/check_help.py` must
  pass; the help topic is beginner-audience and must not expose protocol jargon.
* **Version honesty:** the change is validated as an unreleased working-tree change on top of
  v0.7.2; `pio` builds and the firmware version string stay at 0.7.2 until a human decides on a
  release.

## 6. Open questions for the human owner

1. **Sound default (resolved for now).** `ui.sound=0` on **every** board: sound is opt-in until
   the buzzer is bench-verified on hardware. Revisit once hardware QA confirms audible output on
   the T1000-E and the optional RAK18001.
2. **Which battery thresholds should drive the visual low-battery/critical-battery warnings?**
   The indicator follows the engine's battery policy (`LowBattery`/`CriticalBattery` events), so
   the answer belongs in that policy, not in the indicator table; the user-visible percentages
   still need a human decision.
3. **Should quiet mode be reachable from the button?** A long-press gesture could silence a noisy
   node without an app, but it would collide with the existing 3 s press that forces an announce;
   any future gesture needs its own decision.
