# OpenMesh hardware support

**Status:** v1.0.1 · normative for the four reference boards
**Firmware:** `firmware/` (PlatformIO, C++17) · **Flashers:** `apps/flasher/` (web), `tools/flash/` (CLI)

OpenMesh v0.1 supports four reference boards. All four run the same firmware codebase; the board
difference is a pin map (`firmware/boards/<board>.cpp`), a radio configuration (SX1262 or
LR1110) and a default role.

---

## 1. Support matrix

| | Seeed SenseCAP T1000-E | RAK WisBlock 4631 (solar enclosure) | Seeed SenseCAP Solar Node P1 | Heltec Wireless Tracker |
| --- | --- | --- | --- | --- |
| **PlatformIO env** | `t1000e` | `rak4631_solar` | `seeed_solar` | `heltec_tracker` |
| **MCU** | nRF52840, Cortex-M4F 64 MHz | nRF52840, Cortex-M4F 64 MHz | nRF52840, Cortex-M4F 64 MHz | ESP32-S3, dual Xtensa LX7 |
| **Radio** | Semtech LR1110 | Semtech SX1262 (RAK4630 module) | Semtech SX1262 | Semtech SX1262 |
| **Radio driver** | RadioLib `LR1110` | RadioLib `SX1262` | RadioLib `SX1262` | RadioLib `SX1262` |
| **TCXO** | 1.6 V (DIO3) | 1.8 V (DIO3) | 1.8 V (DIO3) | 1.8 V (DIO3) |
| **RF switch** | internal (LR1110) | DIO2 | DIO2 + external RXEN | DIO2 |
| **GNSS** | Airoha (115200 baud) | optional RAK1910/RAM12500 (9600) | L76KB (9600) | L76K/UC6580 (115200) |
| **Screen** | none | none | none | 0.96" ST7735S TFT 160×80 |
| **Flash** | 1 MiB internal | 1 MiB internal | 2 MiB QSPI (P25Q16H) | 8 MiB |
| **USB** | USB-C CDC (TinyUSB) | USB-C CDC | USB-C CDC | USB-C CDC + USB-JTAG |
| **BLE** | Bluefruit NUS | Bluefruit NUS | Bluefruit NUS | NimBLE NUS |
| **WiFi** | no | no | no | yes (ESP32-S3) |
| **Solar** | no (USB charge only) | yes (solar enclosure/MPPT) | yes (integrated) | no |
| **Battery** | 700 mAh LiPo, IP65 | external pack (18650/LiPo) | integrated pack, IP66 | USB / small LiPo |
| **Antenna** | internal (soldered) | external SMA/IPEX | external IPX | external IPEX (2.4 GHz + LoRa) |
| **Default role** | tracker/client | repeater | repeater/gateway | tracker/client |
| **Bootloader** | Adafruit UF2 | Adafruit UF2 (or RAK bootloader) | Adafruit UF2 | Espressif (esptool/USB-JTAG) |
| **Flash method** | UF2 copy, CLI, nrfutil | UF2 copy, CLI, nrfutil/J-Link | UF2 copy, CLI, nrfutil | WebSerial, esptool, CLI |

All boards are supported by the same firmware feature set: signed announces, managed flood
relaying, deduplicated forwarding, AEAD direct and channel messages, acknowledgements,
store-and-forward on repeaters, USB/BLE companion link, GNSS NMEA parsing, battery/solar
telemetry and region duty-cycle budgeting. Store-and-forward is enabled by default on repeaters
and gateways only (it needs the larger flash/queue budget and mains/solar power).

**Opt-in page cache (v0.9.0).** The firmware can additionally cache public OMPage
blocks/manifests and answer flow-C requests, but only after `pages.cache=1` is set and never for
direct or private-channel content. The cache unit is a 2 KiB slot. The compiled ceiling is derived
from the documented flash size (1/64 of flash, capped at 64 KiB, rounded down to 4 KiB); the runtime
`pages.max_bytes` can only lower it. These are **size-policy** ceilings, not flash-wear or endurance
measurements (endurance is hardware QA). Contract:
[pages-repeater-cache.md §3](../design/pages-repeater-cache.md#3-cache-unit-and-per-board-limits).

| Board | Documented flash | Page-cache ceiling | Slots (2 KiB) | Default cache |
| --- | --- | --- | --- | --- |
| T1000-E | 1 MiB internal | 16 KiB | 8 | off |
| RAK4631 solar | 1 MiB internal | 16 KiB | 8 | off |
| Seeed Solar P1 | 2 MiB QSPI | 32 KiB | 16 | off |
| Heltec Tracker | 8 MiB | 64 KiB | 32 | off |

The cache shares `InternalFS`/LittleFS with the identity, config, sequence and store blobs. On the
nRF52 boards the application partition and SoftDevice leave less usable flash than the raw 1 MiB,
which is why the ceiling is deliberately small and opt-in. The firmware storage backend does not
use the Seeed P1's 2 MiB QSPI or the Heltec module's 8 MiB in v0.9, so those ceilings are a
conservative fraction of the documented total rather than a claim that the whole part is
cacheable. Enabling the cache does not change the board's role or its store-and-forward quota.

> **First article (2026-11-26/27):** the Seeed T1000-E and RAK WisBlock 4631 now build locally with
> PlatformIO, flash via UF2/nrfutil, boot, report `radio=ok`, answer the USB companion
> Ping/Hello/Stats, and pass a two-node RF test in both directions on their product images
> (`t1000e`, `rak4631_solar`) with USB and BLE coexisting (SoftDevice enabled in setup, BLE
> advertising starts ~5 s after boot); their BLE-closed variants (`t1000e_usb`, `rak4631_usb`) are
> also verified. Open issues: BLE NUS companion session not yet exercised, sleep current / deep
> sleep and battery calibration unmeasured. The other two board targets still need first-article
> build/boot checks. Build fixes and the verified/not-yet-verified list live in
> [firmware/README.md §8.1](../../firmware/README.md); the detailed hand-off state is in
> [hardware bring-up status, 2026-11-27](bringup-status-2026-11-27.md).

---

## 2. Pinouts

Pin numbers are **Arduino/RadioLib pin indices** as used by the vendor Arduino core. On the nRF52
boards these equal the raw nRF GPIO number (`port × 32 + pin`), which is the convention of the
vendor variants. Sources are listed per board; the firmware definition lives in
`firmware/boards/<board>.cpp`, with the shared LED/buzzer/button capability table in
`firmware/boards/board.h` (§2.5).

### 2.1 Seeed SenseCAP T1000-E

Source: vendor nRF52 variant (Seeed open hardware) — see `firmware/NOTICE`. The LED wiring is
cross-checked against Seeed's T1000-E Arduino core variant and LoRaWAN firmware configuration
(links in the LED note below).

| Function | Pin | nRF GPIO | Notes |
| --- | --- | --- | --- |
| Radio SCK | 11 | P0.11 | |
| Radio MISO | 40 | P1.08 | |
| Radio MOSI | 41 | P1.09 | |
| Radio NSS | 12 | P0.12 | |
| Radio RESET | 42 | P1.10 | |
| Radio DIO1/IRQ | 33 | P1.01 | |
| Radio BUSY | 7 | P0.07 | DIO2 used as BUSY |
| Radio TCXO | — | DIO3 | 1.6 V, internal RF switch |
| GNSS UART TX (MCU) | 13 | P0.13 | Serial1 |
| GNSS UART RX (MCU) | 14 | P0.14 | Serial1 |
| GNSS enable | 43 | P1.11 | active HIGH |
| GNSS reset | 47 | P1.15 | |
| Battery ADC | 2 | P0.02 / AIN0 | ×2.0 divider, 12-bit |
| Charge done | 36 | P1.04 | CHARGE_DONE; asserted when the battery has finished charging (the modelled `ChargeComplete` event) |
| Charging state | 35 | P1.03 | CHARGE_STA; actual charging state, **not modelled** — polarity bench-unverified |
| USB detect | 5 | P0.05 | |
| Notification LED | 3 | P0.03 | red channel of the red/green indicator; carries the indicator patterns (see note) |
| Green LED | 24 | P0.24 | green channel of the same indicator; defined but kept off by this firmware |
| User button | 6 | P0.06 | |
| Sensor rail enable | 4 | P0.04 | |
| 3V3 enable | 38 | P1.06 | |
| Buzzer enable | 37 | P1.05 | asserted HIGH during indicator init |
| Buzzer tone | 25 | P0.25 | vendor PWM output (`firmware/variants/Seeed_T1000-E/variant.h`) |

> **T1000-E LED note.** Seeed specifies one status LED ("1\*LED and 1\* buzzer to indicate
> status", [T1000-E introduction](https://wiki.seeedstudio.com/t1000_e_intro/)) and its DFU
> instructions call it green ("the green LED will be solid on",
> [Get Started with Meshtastic](https://wiki.seeedstudio.com/sensecap_t1000_e/)); that is the
> green channel on P0.24. The same board also has a **red** channel on P0.03: Seeed's T1000-E
> Arduino core variant defines `LED_RED (3)`, `LED_GREEN (24)` and
> `LED_BLUE (PINS_COUNT) // No connection`
> ([variant.h](https://github.com/Seeed-Studio/Adafruit_nRF52_Arduino/blob/master/variants/Seeed_Tracker_T1000_E_LoRaWAN/variant.h)),
> Seeed's open-source T1000-E LoRaWAN firmware config sets `USER_LED_G 24 // P0.24` and
> `USER_LED_R 3 // P0.3`, and its `00_blinky` example alternates the two channels
> ([smtc_hal_config.h](https://github.com/Seeed-Studio/Seeed-Tracker-T1000-E-for-LoRaWAN-dev-board/blob/main/smtc_hal/inc/smtc_hal_config.h),
> [main_blinky.c](https://github.com/Seeed-Studio/Seeed-Tracker-T1000-E-for-LoRaWAN-dev-board/blob/main/apps/examples/00_blinky/main_blinky.c)).
> A MeshCore T1000-E change that drives the red channel for charge indication (solid when charged,
> breathing while charging) was checked on hardware in all three charger states
> ([MeshCore PR #42](https://github.com/IoTThinks/MeshCore/pull/42)), following the stock Seeed
> firmware's charge indication. That is stock-firmware behaviour: this firmware uses the red
> channel for its notification patterns, and its charge event is charge-complete (P1.04
> CHARGE_DONE, battery full), **not** the start of charging.
>
> So the colour is **firmware-selectable between red and green** (two GPIO channels), not a
> multi-colour RGB LED and not a revision-dependent colour. No blue channel is defined or
> documented for this board — `LED_BLUE` is explicitly "No connection" in the Seeed variant and
> MeshCore's T1000-E variant likewise has `LED_BLUE (-1) // No blue led`
> ([variant.h](https://github.com/meshcore-dev/MeshCore/blob/main/variants/t1000-e/variant.h));
> the "1\*LED" count refers to one physical indicator, not a single colour. This firmware drives the
> **red** channel (P0.03) for the notification patterns and keeps the green channel (P0.24) off, so
> green is not the notification colour; there is no blue channel and the indicator is not RGB. A
> bench check can confirm the channels in a scratch probe build (`t1000e_probe`/`LED_BUILTIN` is
> P0.24, so a one-line temporary `pinMode`/`digitalWrite` on pin 3 is enough): the red channel lights
> while P0.24 lights green.

The firmware asserts the buzzer **enable** rail (P1.05) and drives the **tone** line (P0.25) as an
on/off chirp; it does not generate a musical PWM waveform. Whether the fitted part is active
(audible with a steady level) or passive (needs a PWM tone) is **unverified on hardware** — treat
sound on this board as best-effort.

### 2.2 RAK WisBlock 4631 (RAK solar enclosure)

Source: RAK4631/RAK4630 datasheet and RAK variant definitions.

| Function | Pin | nRF GPIO | Notes |
| --- | --- | --- | --- |
| Radio SCK | 43 | P1.11 | |
| Radio MISO | 45 | P1.13 | |
| Radio MOSI | 44 | P1.12 | |
| Radio NSS | 42 | P1.10 | |
| Radio DIO1/IRQ | 47 | P1.15 | |
| Radio BUSY | 46 | P1.14 | |
| Radio RESET | 38 | P1.06 | |
| Radio power enable | 37 | P1.05 | must be HIGH before init |
| Radio TCXO | — | DIO3 | 1.8 V, DIO2 = RF switch |
| GNSS UART TX (MCU) | 16 | P0.16 | Serial1 (optional module) |
| GNSS UART RX (MCU) | 15 | P0.15 | Serial1 |
| 3V3_S enable (GNSS) | 34 | P1.02 | HIGH powers peripheral rail |
| GNSS PPS | 17 | P0.17 | optional |
| Battery ADC | 5 | P0.05 / AIN0 | ×1.73 divider, 12-bit |
| Green LED | 35 | P1.03 | not used for notifications |
| Blue LED | 36 | P1.04 | **notification LED** (green is not the notification colour) |
| User button | 9 | P0.09 | |
| Buzzer | 21 | P0.21 | optional RAK18001 |

### 2.3 Seeed SenseCAP Solar Node P1

Source: vendor variant definitions and Seeed SenseCAP Solar Node documentation.

| Function | Pin (vendor) | MCU/nRF GPIO | Notes |
| --- | --- | --- | --- |
| Radio SCK | D8 | P1.13 | |
| Radio MISO | D9 | P1.14 | |
| Radio MOSI | D10 | P1.15 | |
| Radio NSS | D4 | 4 | |
| Radio DIO1/IRQ | D1 | 1 | |
| Radio BUSY | D3 | 3 | |
| Radio RESET | D2 | 2 | |
| Radio RXEN | D5 | 5 | external RF switch RX enable |
| Radio TCXO | — | DIO3 | 1.8 V, DIO2 = RF switch |
| GNSS UART TX (MCU) | D7 | 7 | L76KB |
| GNSS UART RX (MCU) | D6 | 6 | L76KB |
| GNSS enable | D18 | 18 | |
| GNSS reset | D17 | 17 | |
| GNSS standby/wake | D0 | 0 | |
| Battery ADC | D16 | P0.31 | ×3.3 divider |
| Battery read enable | D19 | P0.14 | |
| LED (D12 "Breathing") | 12 | P0.19 | notification LED used by the indicator (Arduino D12 maps to P0.19) |
| LED (D11 "User") | 11 | P0.15 | **not modelled**; role/colour undocumented |
| User button | D13 | 13 | |

The P1 uses a XIAO-nRF52840-class pin map; the D-numbered macros in the vendor variant are the
authoritative Arduino pin numbers.

### 2.4 Heltec Wireless Tracker V1.1

Source: Heltec schematic and vendor variant definitions.

| Function | Pin | Notes |
| --- | --- | --- |
| Radio SCK | 9 | |
| Radio MISO | 11 | |
| Radio MOSI | 10 | |
| Radio NSS | 8 | |
| Radio DIO1/IRQ | 14 | |
| Radio BUSY | 13 | |
| Radio RESET | 12 | |
| Radio TCXO | — | 1.8 V, DIO2 = RF switch |
| GNSS UART TX (MCU) | 34 | UC6580/L76K |
| GNSS UART RX (MCU) | 33 | |
| GNSS reset | 35 | |
| GNSS PPS | 36 | |
| GNSS/Front-end power (VEXT) | 3 | active HIGH, also powers TFT/LNA |
| Battery ADC | 1 | GPIO1, ×4.9·1.045 divider |
| ADC divider enable | 2 | active HIGH |
| TFT CS | 38 | ST7735S |
| TFT DC | 40 | |
| TFT RESET | 39 | |
| TFT backlight | 21 | |
| TFT SCK | 41 | |
| TFT MOSI | 42 | |
| Status LED | 18 | |
| User button | 0 | BOOT button |

### 2.5 Status indicators and button feedback

Source: `firmware/boards/board.h` (the shared capability table the board files copy) and the
per-board pins above. **Status of this behaviour:** unreleased working-tree change on top of
v1.0.1 (released). The normative pattern model is
[indicators.md §3](../design/indicators.md).

| Board | Notification LED | Colour | Other LED | Buzzer | Charge-done sense | Indicator defaults |
| --- | --- | --- | --- | --- | --- | --- |
| `t1000e` | P0.03 | red | P0.24 green (defined, kept off; no blue channel, not RGB) | P1.05 enable + P0.25 tone | yes, charge-done P1.04 (CHARGE_DONE) | `ui.sound=0`, `ui.heartbeat=1` |
| `rak4631_solar` | P1.04 | blue | P1.03 green (not used for notifications) | P0.21 (optional RAK18001) | no | `ui.sound=0`, `ui.heartbeat=0` |
| `seeed_solar` | P0.19 (D12) | not documented | P0.15 (D11 user LED, not modelled) | none | no | `ui.sound=0`, `ui.heartbeat=0` |
| `heltec_tracker` | GPIO18 | not documented | none modelled | none | no | `ui.sound=0`, `ui.heartbeat=1` |

Buttons: T1000-E P0.06, RAK4631 P0.09, Seeed Solar P1 D13, Heltec Tracker GPIO0 (BOOT). A short
press gives `ButtonPress` feedback; the existing 3 s press forces an announce and gives
`ButtonLongPress` feedback.

* The firmware **cannot create a colour the hardware does not have** and never claims to: each
  colour channel is a hardware fact, and the shared table selects which channel is the
  notification LED. Green is not the notification colour: the RAK4631 uses its blue LED (P1.04)
  and leaves the green one (P1.03) off; the T1000-E's one physical indicator has red (P0.03) and
  green (P0.24) channels — this firmware uses **red** and keeps green off, and there is no blue
  channel and no RGB. On the boards whose LED colour is undocumented (Seeed Solar P1, Heltec
  Tracker) the meaning is carried by blink patterns, never by colour.
* A board without a notification LED, buzzer or button still compiles and behaves as "no
  indicator" for that output. Sound is never played without a buzzer and light is never driven
  without an LED.
* **Charge-done sense: no** means the board cannot sense the charge-complete status, so it never
  shows the battery-full pattern. The T1000-E can, via P1.04 (`CHARGE_DONE`: charge complete /
  battery full); P1.03 (`CHARGE_STA`, actual charging state) is **not modelled** because its
  polarity is bench-unverified, so the firmware does not claim to detect the start of charging.
* The T1000-E buzzer is enabled once (P1.05) and then driven as an on/off chirp on the tone line;
  whether the fitted part is active (audible with a steady level) or passive (needs a PWM tone) is
  unverified on hardware, so sound is best-effort until hardware QA. The RAK4631 buzzer pin is the
  optional RAK18001 module. Sound is **off by default on every board** (an opt-in switch until
  the buzzer is bench-verified) — an owner who fits the module turns it on with `ui.sound=1`;
  without the module the setting is accepted but silent.
* `ui.quiet=1` suppresses all light and sound; `ui.led`, `ui.sound` and `ui.heartbeat` disable
  their output independently. The keys, defaults and the v4 `om_cfg.bin` migration are documented
  in [firmware/README.md §3.2](../../firmware/README.md) and
  [COMPANION-API.md §4](../architecture/COMPANION-API.md).

---

## 3. Flashing

Step-by-step instructions, artefact names, first-boot checks and recovery:
**[flashing guide](../guides/flashing.md)**. The sections below are the board-specific reference
for the same operations.

### 3.1 Web flasher (easiest, ESP32-S3 only)

Open `apps/flasher/index.html` over `http://localhost:8000` (WebSerial needs a secure context;
`file://` works for everything except in-browser flashing). Click **Flash from this browser** on
the Heltec card. Chrome/Edge 89+ required. nRF52 cards link to the UF2 download and show
drag-to-drive instructions.

### 3.2 CLI (`tools/flash/openmesh-flash`)

Works for every board, no root, resolves the latest GitHub release and verifies SHA-256.

```bash
tools/flash/openmesh-flash --list
tools/flash/openmesh-flash --board auto --dry-run
tools/flash/openmesh-flash --board t1000e
tools/flash/openmesh-flash --board heltec_tracker --port /dev/ttyACM0
```

Fedora permissions and udev notes: `tools/flash/README.md`.

### 3.3 nRF52 boards: UF2 drag-and-drop

1. Put the board in bootloader mode:
   * T1000-E: double-tap the side button. Drive name `T1000E`.
   * RAK4631 solar: double-tap reset. Drive name `RAK4631`.
   * Seeed Solar P1: double reset. Drive name `SEEEDSOLAR`.
2. A mass-storage drive appears (the board also reboots into it automatically if you copy while
   running the Adafruit bootloader is not possible — enter bootloader first).
3. Copy `openmesh-<board>.uf2` to the drive. The bootloader verifies and reboots.
4. First boot generates the node identity and starts announcing.

If a RAK4631 has the stock RAK bootloader instead of the Adafruit UF2 bootloader, flash with
`nrfutil` over USB or a J-Link/SWD probe:

```bash
# nrfutil (Nordic) with a .zip DFU package produced from the PlatformIO .hex
nrfutil pkg generate --hw-version 52 --sd-req 0x00 \
  --application firmware/.pio/build/rak4631_solar/firmware.hex package.zip
nrfutil dfu usb-serial -pkg package.zip -p /dev/ttyACM0
# or SWD
openocd -f interface/cmsis-dap.cfg -f target/nrf52.cfg \
  -c "program firmware/.pio/build/rak4631_solar/firmware.elf verify reset exit"
```

### 3.4 ESP32-S3: esptool

```bash
# merged image (offset 0) — what releases and the web flasher use
esptool.py --chip esp32s3 -p /dev/ttyACM0 -b 921600 \
  write_flash 0x0 openmesh-heltec_tracker-full.bin

# or from a PlatformIO build (bootloader + partitions + app)
esptool.py --chip esp32s3 -p /dev/ttyACM0 -b 921600 \
  write_flash --flash_mode dio --flash_freq 80m --flash_size 8MB \
  0x0 firmware/.pio/build/heltec_tracker/bootloader.bin \
  0x8000 firmware/.pio/build/heltec_tracker/partitions.bin \
  0xe000 ~/.platformio/packages/framework-arduinoespressif32/tools/partitions/boot_app0.bin \
  0x10000 firmware/.pio/build/heltec_tracker/firmware.bin
```

Force download mode with BOOT + RESET if the port is busy or the board does not enumerate.

### 3.5 Building from source

```bash
python3 -m pip install -U platformio
cd firmware
pio run -e t1000e           # or rak4631_solar, seeed_solar, heltec_tracker
pio run -e t1000e -t upload # uses nrfutil/esptool as configured
pio test -e native          # host protocol tests (platform-native compiler)
```

The nRF52 environments use the Meshtastic `platform-nordicnrf52` fork for its board definitions
(`tracker-t1000-e`, `wiscore_rak4631`, `seeed_solar_node`) and the Adafruit nRF52 Arduino core.
No Meshtastic application code is used. Details and pin-map citations: `firmware/README.md` and
`firmware/NOTICE`.

---

## 4. Power budget

All numbers are **estimates from datasheets and vendor documentation** for v0.1 firmware. They
are targets to be measured on real hardware (see `firmware/README.md` "Known issues"); treat them
as ±30 %. Measured values replace this table when field data lands.

### 4.1 Current by mode

| Mode | T1000-E (nRF52) | RAK4631 solar | Seeed Solar P1 | Heltec Tracker (ESP32-S3) |
| --- | --- | --- | --- | --- |
| MCU active (radio RX idle) | ~7 mA | ~7 mA | ~7 mA | ~45 mA |
| + SX1262/LR1110 RX | ~13 mA | ~13 mA | ~13 mA | ~52 mA |
| TX burst @ 14 dBm (240 B) | ~55 mA for ~610 ms | ~55 mA | ~55 mA | ~95 mA |

*Since v0.5.0 the firmware defaults TX power to `min(region legal max, board PA cap)` — up to
22 dBm on SX1262 boards and 15 dBm on the T1000-E LR1110. The 14 dBm column above is the
measurement baseline; higher power raises TX current roughly 1.5–2× at 22 dBm.*
| GNSS tracking | ~25 mA (Airoha) | ~25 mA (optional) | ~20 mA (L76KB) | ~25 mA (UC6580) |
| TFT on | — | — | — | +15–25 mA |
| Light sleep (RTC tick) | ~1.5 mA | ~1.5 mA | ~1.5 mA | ~250 µA |
| Deep sleep (MCU off, radio off) | ~15 µA | ~15 µA | ~15 µA | ~10 µA |

### 4.2 Average consumption by role

Assumptions: MEDIUM_FAST (SF9/250 kHz), 240-byte frame ≈ 610 ms airtime, announce every 30 min
(clients) / 60 min (repeaters), position every 5 min for trackers, telemetry every 15 min,
receiver left on (current firmware — see known issues).

| Role | Dominant cost | Estimated average | Battery life / energy |
| --- | --- | --- | --- |
| T1000-E tracker (RX on, position 5 min) | 13 mA RX + 1.5 s/h TX + 25 mA GNSS 2 min/5 min | **~13–16 mA** | 700 mAh ÷ 14.5 mA ≈ **2 days** (GNSS on); weeks with deep-sleep firmware (roadmap) |
| Heltec tracker (WiFi off, screen dim, GNSS duty) | 52 mA RX + screen + GNSS | **~75–95 mA** | 1000 mAh pack ≈ **11–13 h**; USB-powered typical |
| RAK4631 repeater (solar, RX 24/7) | 13 mA RX | **~13 mA ⇒ 312 mAh/day** (1.15 Wh/day) | 3000 mAh pack ≈ 9 days dark; 5 W panel recovers in ~1.5 peak-sun h |
| Seeed Solar P1 repeater/gateway (GNSS 10 min/h) | 13 mA RX + GNSS duty | **~15 mA ⇒ 360 mAh/day** (1.33 Wh/day) | integrated pack; 5 W panel with 3 peak-sun h ≈ 4× margin |

Airtime is negligible for power: at 610 ms per 240 B and an announce every 30 min, transmit duty
cycle is ~0.03 %. The receiver (and GNSS for trackers) dominates. This is why repeaters are
solar nodes and trackers must deep-sleep between fixes (roadmap M1).

### 4.3 Solar sizing

```
daily_energy_mAh = average_current_mA × 24 h
panel_needed_W   = daily_energy_mAh × 3.7 V ÷ (peak_sun_hours × derate)
```

Use **derate = 0.55** for a fixed, non-tilted solar panel in northern Europe (winter, dirt,
converter losses) and **1.0 h** minimum winter peak-sun equivalent for dimensioning, or add a
battery sized for 7–10 dark days.

Worked examples:

* RAK repeater, 312 mAh/day: `0.31 Ah × 3.7 V = 1.15 Wh/day`. With 1.5 winter peak-sun h and
  0.55 derate: `1.15 ÷ (1.5 × 0.55) ≈ 1.4 W` panel minimum. A **5 W panel** gives ~3.5× winter
  margin and covers a 7-day dark spell with a 3 Ah pack (7 × 0.31 = 2.2 Ah).
* Seeed Solar P1, 360 mAh/day: `1.33 Wh/day` → ~1.6 W minimum; the integrated 5 W panel is
  comfortable.
* Add 20 % headroom if the node also acts as a store-and-forward relay during high traffic.

Keep the solar panel **above the snow line and clear of the antenna**, angle it at
`latitude × 0.87` degrees from horizontal (northern hemisphere, facing south), and use an MPPT
charger. A flat panel on a ridge collects 30–50 % less than an angled one in winter.

---

## 5. Enclosure and antenna guidance

* **Antenna first, radio second.** Never power the radio without an antenna. At 14 dBm the
  SX1262/LR1110 is tolerant for short tests, but a mismatched load can still damage the PA over
  time.
* **nRF52 boards with internal antennas** (T1000-E): keep the device away from metal, and do not
  enclose it in a metal case or place it on a metal surface. The antenna is at the opposite end
  from the USB connector.
* **External antennas** (RAK, Seeed P1, Heltec): use a half-wave dipole or a 5/8 λ whip tuned for
  the region (868 MHz EU, 915 MHz US/AU, 923 MHz AS). A 3 dBi whip on a 1–2 m mast outperforms a
  10 dBi patch aimed at the wrong ridge.
* **Cable loss matters more than antenna gain.** RG-58 at 868 MHz loses ~0.6 dB/m; LMR-200
  ~0.3 dB/m. Keep the radio and antenna close, or accept the loss. Never coil excess coax.
* **IP rating**: T1000-E is IP65 (splash), the RAK solar enclosure and Seeed P1 are IP66/67.
  If you add a cable gland, use a breathable membrane vent to avoid condensation.
* **Thermal**: Li-ion loses capacity below 0 °C and must not charge below 0 °C. Solar nodes in
  freezing climates need the battery insulated or a LiFePO4 pack.
* **Lightning**: a mast on a ridge is a lightning target. Ground the mast, use a coax
  surge arrestor, and keep the radio in a grounded enclosure — or accept the risk for a cheap
  node.
* **Mounting**: ridge-top or above the tree line beats a 10 dBi antenna in a valley. Height
  gains (Fresnel zone clearance) matter more than gain. Aim for line of sight over the expected
  peer set; 1–2 m above the roof is a good compromise.

---

## 6. Sourcing

Prices are indicative and change; verify region/band before ordering.

| Item | Where | Notes |
| --- | --- | --- |
| Seeed SenseCAP T1000-E | Seeed Studio store / Mouser / Digi-Key | "T1000-E for Meshtastic" variant; includes internal antenna and 700 mAh battery |
| RAK WisBlock 4631 starter kit | RAKwireless store / Digi-Key / Mouser | RAK4631 + RAK19007 base board + antenna |
| RAK solar enclosure + MPPT | RAKwireless store | "RAK Solar Enclosure" / "WisBlock Solar Unify" |
| Seeed SenseCAP Solar Node P1 | Seeed Studio store | Complete IP66 solar node with L76KB GNSS |
| Heltec Wireless Tracker V1.1 | Heltec store / AliExpress official store | Check band (868/915) and antenna connector |
| 868/915 MHz antennas | RAKwireless, Taoglas, Pulse, local ham suppliers | Half-wave dipole or 5/8 λ whip, ≤3 dBi |
| Low-loss coax (LMR-200/RG-58) | RF suppliers | N/SMA or IPEX adapters as required |
| Solar panels 5–10 W, 6 V/12 V | Local solar suppliers | Match the MPPT input range |
| 18650 / LiFePO4 packs | Local battery suppliers | Protected cells, temperature-rated |
| IP66/67 enclosures | Hammond, Fibox, local electrical suppliers | Add cable glands + vent |

---

## 7. Firmware roles

| Role | Boards | Behaviour |
| --- | --- | --- |
| `tracker` | T1000-E, Heltec Tracker | Announces every 30 min, shares GNSS position every 5 min (channel + gateway fallback), low-power aware, BLE/USB companion. |
| `repeater` | RAK solar, Seeed Solar P1 | Announces every 60 min, floods all floodable frames with TTL−1, stores encrypted envelopes for offline peers (72 h / capacity-bounded), no position sharing. Optionally caches public page blocks (`pages.cache=1`, off by default) and serves flow-C requests from them. |
| `gateway` | Seeed Solar P1, RAK (optional) | Repeater + telemetry beacons to a status channel; WiFi/Ethernet bridge support is v0.2+ (ESP32 WiFi/BLE hardware present). |
| `client` | any board via companion `ConfigSet node.class=client` | Companion-attached node; app owns messaging. |

Role is set at build time by the board default and can be changed at runtime through the
companion API (`node.class`, reboot recommended). Repeaters work standalone: no app is required
after flashing.

---

## 8. Troubleshooting

| Symptom | Likely cause | Fix |
| --- | --- | --- |
| No USB device | Charge-only cable, missing bootloader mode | Try another cable; put board in bootloader/download mode |
| UF2 drive not visible | Board not in bootloader; Linux automount disabled | Double reset; `udisksctl mount -b /dev/sdX1`; check `--list` |
| `esptool` cannot connect | Port busy, wrong board, no download mode | BOOT+RESET; close serial monitors; `--port` explicitly |
| No mesh traffic after flash | No antenna, wrong region, no channel PSK | Attach antenna; set `radio.region`; join the same default channel or add a custom PSK |
| Node never appears for peers | Announce interval not elapsed, TTL/region mismatch | Wait 30–60 min or press the button (3 s) to force an announce |
| Repeater drops traffic | Duty-cycle budget exhausted (EU868/AS923 1 %) | Lower traffic, raise `radio.tx_power` only if legal, check `Stats` over USB |
| GNSS never fixes | Antenna view, wrong baud, VEXT off | Move outdoors; check GNSS enable pin; T1000-E needs 115200 baud (firmware default) |
| Battery reads 0 % | ADC multiplier/table mismatch | Verify board variant; open an issue with `--list-json` output |
