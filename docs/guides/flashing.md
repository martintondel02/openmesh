# Flashing OpenMesh firmware

This guide takes a supported LoRa board from the box to a working OpenMesh node. You do **not** need
to build anything: every release carries ready-to-flash images for the four reference boards. The
same firmware supports the tracker/client and repeater/gateway roles — the role is chosen in the
companion app after flashing, not by a different image.

*Want to read pages on the mesh instead of flashing a radio?* Start with the
[Pages and sites help topic](../../content/help/pages.md) and the web **Pages** screen; this guide
is only about firmware.

## 1. What you need

* One supported board: Seeed SenseCAP T1000-E, RAK WisBlock 4631 solar node, Seeed SenseCAP Solar
  Node P1, or Heltec Wireless Tracker. Pin maps and power numbers:
  [hardware reference](../hardware/boards.md).
* A **USB data cable** (not charge-only), an antenna connected **before** you transmit, and a
  computer with a USB port.
* For the browser path: Chrome/Edge/Opera 89+ (WebSerial) for the ESP32-S3 board; every browser can
  copy the nRF52 UF2 file.
* For the Linux CLI path: Python 3.8+ and, only for the ESP32-S3 board, `esptool`.
* Nothing else: no account, cloud service or serial terminal is required for a first flash.

> **Antenna first.** Never power a board's radio without its antenna connected. Region limits and
> the legal maximum TX power are enforced by the firmware; you choose the region in setup.

## 2. Pick a flashing path

| Path | Boards | Best for |
| --- | --- | --- |
| [Browser flasher](#3-browser-flasher) | all four (WebSerial for ESP32-S3, UF2 download for nRF52) | one-off flash from any desktop, no tools |
| [Linux CLI](#4-linux-cli-recommended-for-updates) | all four | field kits, repeaters, repeatable updates |
| [Manual UF2 copy](#5-manual-uf2-drag-and-drop) | nRF52 boards | Windows/macOS or a browser without WebSerial |
| [Build from source](#6-build-from-source) | all four | development, custom builds, unsupported clones |

Release artefacts are named per board and are published on the
[latest release](https://github.com/martintondel02/openmesh/releases/latest):

| Board | Release artefact | Flash method |
| --- | --- | --- |
| T1000-E | `openmesh-t1000e.uf2` | copy to the `T1000E` drive |
| RAK4631 solar | `openmesh-rak4631_solar.uf2` | copy to the `RAK4631` drive |
| Seeed Solar P1 | `openmesh-seeed_solar.uf2` | copy to the `SEEEDSOLAR` drive |
| Heltec Wireless Tracker | `openmesh-heltec_tracker-full.bin` | WebSerial/esptool, offset `0x0` |

Every artefact has a `.sha256` sidecar, and the release also carries an aggregate
`SHA256SUMS.txt`. The browser flasher and the CLI read the **latest** release automatically, so
these links do not go stale between firmware updates.

## 3. Browser flasher

The flasher is a static page in [`apps/flasher/`](../../apps/flasher/README.md); it needs no build.

```bash
cd apps/flasher
python3 -m http.server 8000
# open http://localhost:8000 in Chrome or Edge
```

1. Connect the board by USB. For the Heltec tracker, if the port does not appear, force download
   mode: hold **BOOT**, tap **RESET**, release **BOOT**.
2. Find the board card and choose the action:
   * **Heltec Wireless Tracker** — **Flash from this browser**. WebSerial prompts for the serial
     port and writes the merged image at offset 0. This replaces the Heltec factory firmware.
   * **nRF52 boards** — the card links the `.uf2` download and shows the copy-to-drive steps; the
     operating system does the flashing, so no WebSerial is involved.
3. Keep the board connected until the page reports completion. The board reboots by itself.

Notes:

* WebSerial needs a secure context. `http://localhost:8000`, `http://127.0.0.1:8000` and HTTPS work;
  opening `index.html` from `file://` still shows the board cards and UF2 downloads but cannot flash
  the ESP32-S3 in-browser. Firefox/Safari have no WebSerial; use the CLI or a Chromium browser.
* The page is deliberately static and loads no remote page content. The ESP32 install button is an
  `esp-web-tools` web component; a fully offline build is described in the
  [flasher README](../../apps/flasher/README.md).

## 4. Linux CLI (recommended for updates)

[`tools/flash/openmesh-flash`](../../tools/flash/README.md) is a single Python 3 script. It resolves
the latest GitHub release (or a tag/local directory you pass), verifies the published SHA-256, and
flashes all four boards. No root is required.

```bash
# one-time, ESP32 boards only
python3 -m pip install --user esptool

# serial permissions (log out and back in afterwards)
sudo usermod -aG dialout "$USER"

# inspect attached USB devices and UF2 drives
tools/flash/openmesh-flash --list

# dry-run: detect, download and verify, but write nothing
tools/flash/openmesh-flash --board auto --dry-run

# flash
tools/flash/openmesh-flash --board t1000e
tools/flash/openmesh-flash --board heltec_tracker --port /dev/ttyACM0
```

Useful options:

```bash
# pin a release instead of "latest"
tools/flash/openmesh-flash --board seeed_solar --release v1.0.1

# flash a local artefact (no network) and verify its hash
tools/flash/openmesh-flash --board t1000e --file ./openmesh-t1000e.uf2 \
  --sha256 "$(sha256sum ./openmesh-t1000e.uf2 | cut -d' ' -f1)"

# flash from a local release directory
tools/flash/openmesh-flash --board seeed_solar --base-url file:///srv/openmesh-release

# full erase (wipes settings/NVS and the node identity on the board) before flashing
tools/flash/openmesh-flash --board heltec_tracker --erase
```

`--dry-run` still detects the board, downloads the artefact and verifies the checksum, then prints
the exact copy/esptool command. Exit codes and Fedora udev notes are in the
[CLI README](../../tools/flash/README.md).

## 5. Manual UF2 drag-and-drop

All nRF52 boards use the Adafruit UF2 bootloader: the board appears as a small USB drive and the
operating system copies the image.

1. Enter the bootloader:
   * **T1000-E** — double-tap the side button. The drive appears as `T1000E`. If it is already
     running OpenMesh, a double reset also works.
   * **RAK4631 solar** — double-tap reset. The drive appears as `RAK4631`. This requires an Adafruit
     UF2 bootloader; a bare RAK4631 needs `nrfutil` or J-Link (see
     [hardware §3.3](../hardware/boards.md#33-nrf52-boards-uf2-drag-and-drop)).
   * **Seeed Solar P1** — double reset. The drive appears as `SEEEDSOLAR`.
2. Download `openmesh-<board>.uf2` from the release and optionally verify it:

   ```bash
   sha256sum openmesh-t1000e.uf2
   cat openmesh-t1000e.uf2.sha256    # compare
   ```

3. Copy the `.uf2` to the drive and let the bootloader finish. It verifies the image, reboots and
   the drive disappears.
4. Do not unplug while the drive is being written.

## 6. Build from source

Only needed for development, custom boards or a firmware change. PlatformIO and the toolchains are
installed automatically.

```bash
python3 -m pip install -U platformio
cd firmware

# build one board (or: rak4631_solar, seeed_solar, heltec_tracker)
pio run -e t1000e

# produce the same flashable artefacts the release ships (UF2 or merged ESP32 image)
bash ci/package_images.sh t1000e .pio/build/t1000e dist
ls dist/

# optional: upload through the configured protocol (nrfutil / esptool)
pio run -e t1000e -t upload
```

The package script converts `firmware.hex` to UF2 with the Adafruit framework's `uf2conv.py`
(family id `0xADA52840`), merges the ESP32-S3 image with `esptool` at offset `0x0`, and writes
`.sha256` sidecars. On macOS/Windows, build under PlatformIO as usual and use the UF2/esptool
command for your board; the flashing artefacts are platform-independent.

Host tests (they replay the frozen wire vectors, no hardware needed):

```bash
# from the firmware/ directory
pio test -e native
# or from the repository root:
./firmware/ci/host_tests.sh
```

## 7. First boot and verification

1. **Light**: `Boot` holds the notification light on; once the radio is initialised and the node is
   configured, `Ready` blinks. On the T1000-E the notification channel is the **red** LED (the green
   channel stays off); the RAK4631 uses its blue LED; the Seeed and Heltec boards use their single
   modelled LED. Pattern details: [status indicators](../design/indicators.md).
2. **Serial console (optional)**: `pio device monitor -b 115200` or any 115200-baud terminal shows
   boot diagnostics and the serial error lines for radio/identity problems.
3. **Companion app**: open the web client or Android app, connect the radio over **USB or BLE**, and
   complete setup (role, region, node name, privacy). The radio appears as a connected peer; the
   default region is `EU868` and must be changed if you are elsewhere — the firmware clamps TX power
   to the legal maximum for the selected region.
4. **Mesh check**: announce once (setup does this), then look for the node in **Nodes** or run a
   loopback message between two nodes. A first boot also generates and persists the node identity;
   back it up from the bridge/Android settings if you plan to rely on it (see
   [identity restore](../operations/identity-restore.md)).

## 8. Updating and recovery

* **Update**: repeat the flash path. Your settings and identity normally survive an app-only flash;
  `--erase` (CLI) / the browser's erase prompt wipes settings and identity, so export a backup first.
* **v1.1.0 images on the nRF52 boards reset on BLE disconnect / bridge start** (fixed on `main`,
  [CHANGELOG](../../CHANGELOG.md)): if a RAK4631 solar, T1000-E or Solar Node P1 running the v1.1.0
  image goes silent whenever a phone disconnects or a bridge connects, flash a build from `main`
  ([§6](#6-build-from-source)) until a release with the fix is published.
* **Bad flash / no boot on nRF52**: re-enter the UF2 bootloader (double-tap/double-reset above) and
  copy the image again. The bootloader itself is not overwritten by an app flash.
* **RAK4631 without a UF2 bootloader**: use `nrfutil` with a DFU package or a J-Link/SWD probe; the
  exact commands are in [hardware §3.3](../hardware/boards.md#33-nrf52-boards-uf2-drag-and-drop).
* **ESP32-S3 stuck / port busy**: hold **BOOT**, tap **RESET**, release **BOOT**, then flash again.
  If a corrupted NVS blocks boot, use `--erase` once.
* **Never** power a board without its antenna, and do not leave a bare board transmitting on a
  region you have not configured.

## 9. Integrity and trust

* Releases publish a per-file `.sha256` and an aggregate `SHA256SUMS.txt`; the CLI verifies the
  checksum before writing, and the browser flasher installs the published release artefact from the
  latest release.
* Firmware images are **not** code-signed by a hardware secure-boot chain on these boards; the
  checksum proves you got the published bytes, not that a bootloader enforces them. Verify hashes
  yourself when downloading manually.
* Report a mismatch or an unexpected binary instead of flashing it: see
  [`SECURITY.md`](../../SECURITY.md).

## 10. Troubleshooting

| Symptom | Fix |
| --- | --- |
| No `T1000E`/`RAK4631`/`SEEEDSOLAR` drive | Re-enter the bootloader (double-tap/double-reset); try another USB cable/port; check `--list`. |
| Browser flasher says WebSerial is missing | Use Chrome/Edge/Opera 89+ over `localhost`/HTTPS; Firefox and Safari cannot flash the ESP32-S3. |
| `The port is busy` / cannot open `/dev/ttyACM0` | Close serial monitors, add yourself to `dialout`, log out/in; try `--erase` in download mode. |
| ESP32-S3 not detected | Hold **BOOT**, tap **RESET**, release **BOOT**; use a data cable; try another port. |
| `esptool is not installed` | `python3 -m pip install --user esptool`. |
| `sha256 mismatch` | Delete `~/.cache/openmesh-flash` and retry; verify a `--file` yourself. |
| Board boots but no mesh traffic | Check antenna, region (`EU868` default), companion connection, and that both nodes share a channel. |
| Radio reports an error / no identity | Power-cycle; if it persists, a full erase (`--erase`) regenerates identity/config — back up first. |

## 11. Related documentation

* [Hardware reference: boards, pin maps, power, raw esptool/nrfutil commands](../hardware/boards.md)
* [Firmware README: build matrix, config keys, architecture](../../firmware/README.md)
* [Status indicators: light/sound/button patterns](../design/indicators.md)
* [Web flasher README](../../apps/flasher/README.md) · [CLI flasher README](../../tools/flash/README.md)
* [User guide](user-guide.md) · [Quick start](../QUICKSTART.md) · [Install guide](../INSTALL.md) ·
  [Troubleshooting](troubleshooting.md)
* [Identity backup and restore](../operations/identity-restore.md)
