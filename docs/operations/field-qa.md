# Real-radio field QA — plan and report template

**Status:** **not yet performed.** This is the owner gate that turns "source + CI" into a dated,
measured field report. Until it is completed, the honest release status is *engineering-complete,
field QA pending*, not "recommended for real use".
**Applies to:** v1.0.2 firmware, bridge and clients on the four reference boards.
**Related:** [flashing guide](../guides/flashing.md) · [hardware reference](../hardware/boards.md) ·
[release runbook](release.md) · [security review packet](security-review-packet.md).

> **This document is a plan and a template, not a report.** Anything written as `[fill in]` is a
> field to measure, not a number. Do not replace a fill-in with a simulator estimate, a demo-mode
> observation or a value from another profile. If a measurement cannot be taken, write
> **not measured** and say why.

## 1. What this gate must establish

The v1.0 release notes may only say "field-validated" when this report exists, is dated, names the
hardware and firmware build, and covers:

1. Flash, boot and companion pairing on each supported board.
2. Text delivery and ACK behaviour on real radios, at a stated distance and profile.
3. A media round-trip (image and voice) with real bytes and real airtime.
4. Store-and-forward through a repeater with the recipient genuinely offline.
5. A backbone link (and, if tested, the opt-in OBB/2 session) across a real network path.
6. A power/battery observation over a stated interval.
7. Failure, rollback and recovery: reflash, factory reset, identity restore, bad-config recovery.
8. Evidence sufficient for someone else to reproduce the result.

Simulator and demo-mode results are **not** field QA. Firmware host-vector replay is **not** field
QA. A successful flash is **not** proof of range.

### How results are labelled

Every result in the report carries one of these labels:

| Label | Meaning |
| --- | --- |
| **Measured** | A number read from an instrument or a UTC clock for this run (distance, wall time, RSSI/SNR, current, bytes). It must state the method and resolution. |
| **Observed** | A state you saw but did not instrument (a tick changed, the app reconnected, the board rebooted, an LED pattern). No number is implied. |
| **Computed** | A value from the protocol/airtime model or the radio configuration, not from the run. Label it as an estimate. |
| **Not measured** | The field was not captured. Say why; do not copy a value from another run or profile. |

If a sentence mixes two labels (for example "about 18 s" next to a measured 23 s), split it into a
computed estimate and a measured observation. `[fill in]` in the template means "not measured yet",
not zero and not a default.

## 2. Hardware and test kit

| Item | Quantity | Notes |
| --- | --- | --- |
| Reference board: T1000-E | ≥ 2 recommended | Pocket tracker/client; LR1110. |
| Reference board: RAK4631 solar | ≥ 1 recommended | Solar repeater; SX1262. |
| Reference board: Seeed Solar P1 | optional | Solar repeater/gateway; SX1262. |
| Reference board: Heltec Wireless Tracker | ≥ 1 recommended | Tracker/screen/Wi-Fi gateway; ESP32-S3. |
| Antennas matched to each board | one per radio | Connect **before** power-on. Record type/gain. |
| USB **data** cables | one per board | Charge-only cables cause most "no radio" reports. |
| Laptop with the bridge/CLI | 1 | Linux/macOS; serial permissions (`dialout`) for USB radios. |
| Android phone | 1 | BLE/USB companion test; debug APK. |
| USB power meter or inline meter | optional | For current/power observations when the board exposes no telemetry. |
| GPS or surveyed points | 1 | Distance must be measured, not guessed. |
| Stopwatch / clock synced to UTC | 1 | For ACK latency, store-forward windows and duty windows. |
| Camera / screen capture | 1 | Evidence for boot indicators, UI states and serial logs. |
| Optional: attenuator/shielded box | — | For short-range repeatability without crowding the band. |

Record exact board revision, antenna model/gain, cable, host OS, phone model and firmware asset
hash in the report header. Do not publish serial numbers, seeds, tokens or precise home addresses.

## 3. Builds and prerequisites

1. Pick the release under test and download the exact assets. Record the tag and every SHA-256.
2. Confirm the host tools:

   ```sh
   openmesh-bridge --version
   openmesh-cli --version
   tools/flash/openmesh-flash --list
   ```

3. Confirm the firmware asset matches the board and the published sidecar:

   ```sh
   sha256sum openmesh-t1000e.uf2
   cat openmesh-t1000e.uf2.sha256
   ```

4. Use a **temporary data directory** for the test bridge so no personal identity or message store
   is involved: `--data-dir /tmp/openmesh-fieldqa-<date>`. Never point field QA at `~/.openmesh`.
5. Record the region and profile for every node before transmitting. Everyone in a test must use
   the same region and profile unless the test is explicitly about a mismatch.

## 4. Flash and boot checks (per board)

For each board, record the flash method (browser/CLI/manual), artefact, hash verification result and
first-boot indicator. The indicator patterns are normative in
[indicators.md](../design/indicators.md); the exact pattern depends on the board and quiet mode.

| Check | How to observe | Pass criterion | Record |
| --- | --- | --- | --- |
| Bootloader entry | Per-board button sequence in the [flashing guide](../guides/flashing.md) | Drive/port appears | method, port/drive |
| Image write | Browser flasher or `tools/flash/openmesh-flash --board <board>` | Tool reports success, board reboots | tool version, hash |
| First boot | Indicator pattern + serial log if attached | Boot then ready/idle pattern; no boot loop | observed pattern, time |
| Radio initialisation | Companion `Stats` / bridge status | `radio=ok`; no init error | exact status output |
| Region/profile | UI Radio screen or `/api/status` | Matches the test plan | values |
| Companion handshake | BLE/USB pairing, then Ping/Stats | Hello/HelloAck completes; Stats returns | transport, reconnect result |
| Identity | UI node id / `openmesh-cli nodes` against the test bridge | Stable across reboot; no re-key | node id (redact if publishing) |
| Reflash/recovery | Repeat the flash or enter bootloader again | Board returns to a known image | result |

If a board fails, stop and record the failure rather than "working around" it in the report. A board
that only works after an undocumented step is a finding.

## 5. Test plan

### 5.1 Companion pairing and link stability

Test BLE **and** USB where the board supports both. For each:

* pair/connect, send a text, observe Stats, disconnect, reconnect, send again;
* leave idle for a stated interval and confirm the link reports "not answering"/reconnects rather
  than staying silently green (the five link states are in
  [ux-help-system.md §6.1](../design/ux-help-system.md#61-radio-link-states-normative));
* record reconnect behaviour and any manual step needed.

### 5.2 Range, profile and duty measurements

Use at least two radios at measured positions. For each profile under test (`MEDIUM_FAST`,
`LONG_FAST`, `LONG_SLOW` as applicable), record:

* distance (GPS or map), terrain/obstructions, antenna height and orientation;
* TX power setting and region; confirm the firmware did not silently clamp it;
* RSSI/SNR at each end and hop count;
* text sent / ACK received / retries / time to ACK (wall clock, UTC);
* duty-cycle behaviour: the airtime counters before/after and whether the app warned or paced;
* failures and the exact error text.

Do not merge profiles into one "range" number. A result is only comparable with the same profile,
power, antennas and terrain. Airtime values from `openmesh-cli airtime` and the protocol model are
**computed**; the measured quantity is wall-clock time and observed delivery, not the estimate.

### 5.3 Text and ACK

Run a matrix of direct messages and channel messages:

* recipient online, recipient offline with no store-capable relay, recipient offline with a
  repeater;
* short text, long text near the frame/resource boundary, emoji/Unicode;
* one-way and two-way links; a relay in the path;
* app restart mid-send; bridge restart mid-send;
* duplicate/retry behaviour after an ACK is lost.

Record message id (redact the body if sensitive), direction, timestamps, tick state, ACK latency and
whether the message was eventually delivered once or duplicated.

### 5.4 Media round-trip

For one image per tier (Tiny/Medium/High) and one voice note per tier (tiny/medium/high where the
client supports it):

* record the actual bytes, MIME, dimensions/duration and the estimate shown before sending;
* record wall-clock transmit time, retries, completion and whether the receiver rendered/played it;
* record the format the receiver actually saw (AVIF/WebP/JPEG; Codec2/Opus/AAC);
* test cancel and retry on a slow profile;
* test an image that exceeds the profile cap (must be refused or downgraded, never silently cut);
* test receiving while another large transfer is in flight.

### 5.5 Store-and-forward through a repeater

1. Confirm the repeater advertises `STORE` and has store-forward enabled.
2. Take the recipient offline (powered down or out of range) and send a direct message.
3. Record the sender state (queued/held), the repeater's counters and the time.
4. Bring the recipient back within the store TTL and record delivery, ACK and duplicates.
5. Repeat after the TTL (or with a deliberately tiny queue) and record the loss/eviction.
6. Reboot the repeater between store and delivery; record whether the envelope survives.

Do not claim store-and-forward from a simulation. The recipient must be genuinely absent.

### 5.6 Backbone and remote operations

With two bridges on different networks (or a VPS and a home connection):

```sh
openmesh-bridge backbone --data-dir /tmp/openmesh-fieldqa-backbone
openmesh-bridge join 'openmesh://backbone?host=…&port=9443&token=…&node=…' --data-dir /tmp/openmesh-fieldqa-link
openmesh-cli backbone info
openmesh-cli backbone peers
```

Record RTT, reconnect after a forced disconnect, token rotation, and a message crossing the
backbone. Test OBB/2 **only** in a lab/opt-in run (`--protocol v2`), record it as experimental, and
never present it as reviewed or default. For TLS/VPN exposure, follow the
[exposure guide](../guides/backbone-exposure.md); do not expose the API/panel.

### 5.7 Power and thermal

* Record idle and active current with an inline meter where possible, or battery percentage over a
  stated interval with a known battery capacity.
* Exercise: idle, periodic announce, continuous text, one image, one voice note, repeater
  forwarding, BLE connected vs disconnected.
* Record board temperature/thermal throttling if observable and solar input for solar boards.
* State the measurement method. A battery-percentage slope is an **observation**, not a calibrated
  current measurement.

### 5.8 Failure, rollback and recovery

| Scenario | Steps | What to record |
| --- | --- | --- |
| Bad radio setting | Set an out-of-region profile/power, apply, reboot | Rejection/fallback, recovery path |
| Bridge crash/restart | Kill the process mid-send, restart | Queue/dedup/ACK state |
| Repeater power loss | Remove power mid-store, restore | Envelope survival, duplicate |
| Firmware rollback | Reflash the previous known-good image | Data/identity preservation |
| Factory reset | Confirmed reset in UI/API | Identity/messages/keys wiped as documented |
| Identity restore | Restore a `.ombk` on a scratch bridge, restart | New node id active, old id not silently reused |
| Lost API token | Rotate/regenerate | Panel/agent access recovery without data loss |
| Storage full | Fill the data dir/quota | Clear error, no corruption, recovery |

### 5.9 Evidence capture

For every result, capture enough to reproduce it:

* release tag + SHA-256 of every artefact;
* host/board/firmware versions and full config (redact tokens/seeds);
* measured distance, antenna, power, region, profile;
* UTC timestamps and wall-clock durations;
* screenshots/photos of indicators and UI states;
* relevant logs with secrets redacted (never paste `identity.key`, tokens, PSKs, message bodies);
* exact commands and their output for `/api/status`, `/api/nodes`, `/api/backbone`,
  `/api/pages/cache` and `openmesh-cli stats`.

Store evidence in a private directory. Publish only the redacted report.

## 6. Dated report template

Copy this section into a new dated file (for example `docs/operations/field-qa-2026-12-15.md`) when
the test is actually run. Keep the report in the repository only after redaction and owner review.

```markdown
# OpenMesh real-radio field QA — YYYY-MM-DD

**Release:** vX.Y.Z (`<commit>`)
**Report date (UTC):** YYYY-MM-DD
**Operator:** [name/role]
**Location:** [region/country; coarse description only]
**Weather/terrain:** [fill in]
**Boards/firmware:** [board, revision, firmware asset + SHA-256] × N
**Host:** [OS, bridge/CLI version]
**Phone:** [model, Android version, APK hash]
**Antennas:** [model, gain, height/orientation]
**Region/profile under test:** [values]
**Data dir:** temporary (`/tmp/...`), deleted after the run: yes/no

## Summary (one paragraph)

[What was tested, what passed, what failed, what remains unmeasured.]

## 1. Flash and boot

| Board | Method | Artefact + hash | Boot result | Companion | Notes |
| --- | --- | --- | --- | --- | --- |
| [board] | [browser/CLI/UF2] | [name, sha256] | [observed] | [BLE/USB, result] | [fill in] |

## 2. Range / profile / duty (measured)

| Run | Profile | Region | TX power | Distance (measured) | Terrain/antenna | RSSI/SNR | Hops | Text/ACK | Wall time | Duty behaviour |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| R1 | [profile] | [region] | [dBm] | [m/km] | [fill in] | [dBm/dB] | [n] | [x/y] | [s] | [observed] |

**Computed estimate for comparison (not measured):** [from `openmesh-cli airtime` / protocol model]
**Measured result:** [wall-clock delivery, observed ACK, failures]

## 3. Text and ACK

| Case | Direction | Recipient state | Result | ACK latency | Duplicates | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| [case] | [DM/channel] | [online/offline/repeater] | [delivered/queued/lost] | [s] | [n] | [fill in] |

## 4. Media round-trip

| Tier | Kind | Bytes (sent) | MIME seen | Estimate shown | Wall time | Rendered/played | Retries | Notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| [tiny] | [image/voice] | [B] | [mime] | [s] | [s] | [yes/no] | [n] | [fill in] |

## 5. Store-and-forward

| Case | Offline duration | Repeater | Delivered | Duplicates | TTL/eviction result | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| [case] | [h] | [board/build] | [yes/no] | [n] | [fill in] | [fill in] |

## 6. Backbone

| Case | Revision | RTT | Reconnect | Message crossed | Notes |
| --- | --- | --- | --- | --- | --- |
| [case] | [OBB/1 or opt-in OBB/2] | [ms] | [s] | [yes/no] | [fill in] |

## 7. Power

| Mode | Method | Duration | Observation | Notes |
| --- | --- | --- | --- | --- |
| [idle/active] | [meter/battery slope] | [h] | [mA or %/h] | [fill in] |

## 8. Failures and recovery

| Scenario | Result | Data/identity preserved | Recovery time | Notes |
| --- | --- | --- | --- | --- |
| [scenario] | [pass/fail] | [yes/no] | [s] | [fill in] |

## 9. Limitations and unmeasured items

- [ ] [Item that could not be measured, with the reason.]
- [ ] [Item deferred to a second site or later hardware.]

## 10. Sign-off

**Measured by:** [name] · **Reviewed by:** [name] · **Date (UTC):** [YYYY-MM-DD]
**Conclusion:** [field-validated for the tested scope / not field-validated]
**Scope of the claim:** [boards, profiles, distances, media tiers, duration]
```

## 7. What the report may and may not claim

**May claim, if measured across the stated scope:** "text and ACK worked at [distance] on
[profile/region] with [boards]"; "a [tier] image/voice note completed in [wall time]"; "a stored
message was delivered after [duration] through [repeater]"; "the bridge reconnected after [event]".

**May not claim:** "works everywhere", "X km range" from a single run, "battery lasts N days" from a
bench slope, "forward secret", "audited", "signed release" or "recommended for real use" while the
other owner gates in the [release runbook](release.md#2-owner-only-gates-that-block-a-full-v10-release)
remain open.

**Never include:** seeds, tokens, PSKs, message bodies, precise home coordinates, serial numbers or
unredacted logs. The activity log records metadata only; the field report should too.

## 8. Safety, legal and etiquette

* Connect the antenna before transmitting; never transmit into an open connector.
* Use the legal region/profile for your location. Lower power/duty is always legal; the emergency
  override is for genuine emergencies and is not a testing convenience.
* Coordinate channel use with others on the band; do not park a test on a shared frequency for
  hours.
* Respect privacy: ask before sharing anyone's position, and blur faces/plates in evidence photos.
* Stop if a board overheats, smells, or behaves erratically; disconnect power and record the
  failure.

## 9. When this gate closes

When a dated report covers the scope above and is reviewed by the owner, update the
[release runbook](release.md), [ROADMAP](../ROADMAP.md) and [FEATURES](../FEATURES.md) status
wording in the same change. Until then, the only accurate status is **field QA pending**, and this
template remains a plan.
