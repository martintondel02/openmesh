# OpenMesh user guide

**Status:** current release **v1.1.0** ·
last updated **2026-12-15**
**Audience:** someone who wants to install OpenMesh, use each feature and know the trade-off before
they rely on it. Every chapter is short on purpose; the long-form guides and in-app help topics are
linked at the end of each one.

If you only read one other page, read [What OpenMesh can do](../FEATURES.md) — it is the honest
capability matrix, including the things OpenMesh does **not** do yet.

> **Before you trust it with anything important.** OpenMesh v1.1.0 is engineering-complete but not
> field-validated and not externally audited. It has no cross-session forward secrecy. Use it
> alongside a normal messenger, not as your only lifeline.

---

## 0. What you need

* A computer running Linux, macOS or Windows. No account, cloud service or phone number.
* **For demo mode:** nothing else. The bridge runs a virtual mesh on your machine.
* **For real radios:** one or more supported LoRa boards (Seeed T1000-E, RAK4631 solar, Seeed Solar
  P1 or Heltec Wireless Tracker), a USB **data** cable, and an antenna connected before you
  transmit. A second board is needed to test a link; a repeater needs a third or a raised site.
* **For building from source:** Rust 1.85+, Node 22+ and pnpm; Android builds also need the
  SDK/NDK. The repo is developed on a Fedora host without a system C compiler; `./scripts/dev-env.sh`
  wires in `zig cc` there and is a no-op on a normal gcc/clang machine.

**Next step:** [install OpenMesh](#1-install).

## 1. Install

The fastest supported path on Linux x86_64 or macOS Apple Silicon:

```sh
curl -fsSL https://github.com/martintondel02/openmesh/releases/latest/download/install.sh | sh
openmesh-bridge --version        # expect the v1.1.0 release
```

The installer verifies the release `SHA256SUMS.txt` before writing anything, installs the binaries
to `~/.local/bin`, the web bundle to `~/.local/share/openmesh/web`, and creates `~/.openmesh` (data)
and `~/.config/openmesh` (API token) with owner-only permissions. Re-run it to upgrade; it never
overwrites your identity or data. Windows users download the `windows-x86_64` `.tar.gz` from the
[releases page](https://github.com/martintondel02/openmesh/releases) and run it from a terminal;
Linux aarch64 and macOS Intel build from source.

**Trade-off:** the one-line installer trusts the released checksums and GitHub. If you need a
pinned, reproducible version, pass `--version v1.1.0` or build from source. Full platform matrix,
`--system`/`--service` and Docker notes: [install guide](../INSTALL.md).

**Next step:** [try demo mode](#2-demo-mode-without-hardware).

## 2. Demo mode without hardware

```sh
openmesh-bridge --demo
# open http://127.0.0.1:8787
```

Demo mode starts a seeded virtual mesh — conversations, channels, nodes, a map, pages and the Help
Center — with no radio and no network access to your hardware. Nothing it creates is permanent.
For a pure front-end preview without a bridge:

```sh
pnpm --dir apps/web install
pnpm --dir apps/web dev            # http://localhost:5173/?demo=1
```

Deep links such as `/?demo=1&screen=map` and `?media=image` are for screenshots and learning; they
are not a real deployment.

**Trade-off:** demo results are simulated. They cannot prove range, delivery or battery life.
**Next step:** [flash a real radio](#3-flash-a-radio) or [secure your node](#4-first-secure-setup).

## 3. Flash a radio

Every release carries ready-to-flash images; you do not need to build anything. The easiest browser
path (Chromium/Edge for WebSerial on the ESP32 board; nRF52 boards use a UF2 download):

```sh
cd apps/flasher && python3 -m http.server 8000     # open http://localhost:8000
```

The Linux CLI resolves the latest release, verifies SHA-256 and flashes all four boards:

```sh
tools/flash/openmesh-flash --list
tools/flash/openmesh-flash --board t1000e
tools/flash/openmesh-flash --board heltec_tracker --port /dev/ttyACM0
```

Board-specific bootloader entry, artefact names, first-boot light patterns and raw
`nrfutil`/`esptool` recovery commands are in the [flashing guide](flashing.md). Connect the
antenna **before** powering the radio, and do not unplug during a UF2 write.

**Trade-off:** `--erase` wipes board settings and the node identity; flashing a new image does not
migrate a mesh identity. **Next step:** [flashing guide](flashing.md).

## 4. First secure setup

On first run, the web app opens the onboarding wizard. Its last step is **Secure my node**; you can
run it again from the **Secure my node** card in **Settings** (button **Check my security**). That
one action:

* confirms the node identity and sets the node name and role;
* picks the radio region for your country and the recommended profile;
* applies safe defaults (API on loopback, position sharing off, sensible announce interval);
* creates a private channel and shows its invite link/QR.

The bridge API token is a separate secret at `~/.config/openmesh/bridge-token` (mode `0600`); the
panel asks for it when it needs to authenticate. Never share the token, `identity.key` or a channel
invite outside the people you want in the channel.

**Trade-off:** there is no account recovery. Back up the identity before you rely on it.
**Next step:** [identity backup](#9-identity-backup-and-restore) or
[messaging](#5-messaging-and-channels).

## 5. Messaging and channels

1. Open **Chats**. Pick a channel or choose **Create channel**; share **Invite to channel → Share
   invite** (link or QR). Other people choose **Join channel** and paste the invite.
2. For a private conversation, open **Contacts → Add contact**, paste an `openmesh://contact?…`
   invite or scan the QR, then start a chat.
3. Type and send. One tick means "handed to the mesh"; two ticks mean the recipient acknowledged it.
   A message sent while the link is down is shown as queued, not delivered.

Terminal equivalents: `openmesh-cli channels`, `openmesh-cli send --to <node-id> --text "…"` and
`openmesh-cli listen`. A repeater with `STORE` can hold ciphertext for an offline recipient for up
to 72 hours (default).

**Trade-off:** OMP/1 has no forward secrecy, and relays see metadata. A channel cannot be re-keyed
in place; create a new one when membership changes. **Next step:**
[help: messages and offline mail](../../content/help/messaging.md).

## 6. Media and tiny voice

In the chat composer, use the image button (**Tiny / Medium / High / Original**) or the microphone
(**tiny / medium / high** voice). Before you send, the composer shows the actual bytes, estimated
airtime and share of the hourly duty budget; pick the largest tier that fits the active profile.

* **Images:** the client sends the smaller of AVIF and WebP where it can encode both, otherwise
  WebP/JPEG, and labels the real MIME. Tiny is 256 px, Medium 512 px, High 1024 px.
* **Voice:** Codec2 1.3 kbps (tiny) and 3.2 kbps (medium), Opus 12 kbps (high). An 8-second tiny
  note is about 1.4 KiB.
* **Web build prerequisite:** tiny/medium voice needs `./scripts/build-voice-wasm.sh` once. Without
  it the app disables those tiers and keeps Opus; it does not silently upload a raw file.

**Trade-off:** a 5 KiB image is roughly 18 seconds of channel time at `MEDIUM_FAST` before retries
and relays; `Original` is confirmation-gated and disabled on long-range profiles. Use text when
the mesh is busy. **Next step:** [help: images and voice notes](../../content/help/media.md) ·
[media-tier contract](../design/media-tiers.md).

## 7. Position and map

Open **Map**, press **Locate me**, then **Share my position** and choose a contact or channel. The
map shows nodes that have shared a position; the Nodes screen shows role, hops, signal and battery.
Position sharing is off in the secure setup preset; turn it on only for the audience you intend.
The web map uses online tiles when available and falls back to a bundled offline basemap; Android
uses osmdroid with cached tiles.

**Trade-off:** a shared position is a point in time and visible to everyone in that channel. It is
not a tracking or navigation service, and GNSS accuracy depends on the board and sky view.
**Next step:** [help: map and location sharing](../../content/help/map-and-position.md).

## 8. OpenWeb pages and catalog

Open **Pages** in the navigation rail (or the `om://` button in the top bar), paste a full address
such as `om://<64-hex-site-key>/about`, and press **Open**. Saved pages open with zero airtime; the
**Sites** tab lists what this device already has. **Discover** shows unverified catalog hints —
choose **Open** to fetch and verify one; a hint alone never makes a page "checked".

If the page or site is not cached, the web reader shows **Fetch over radio**: pick a known node
and press the button. It asks that peer for the signed manifest and page over the mesh (20 s
timeout), then verifies and saves the result; nothing is fetched until you press it. The CLI has
the equivalent command, and the Android app fetches explicitly when you press **Open** for an
uncached `om://` address (see [Android](#12-android)).

In v1.1.0, a valid `om://` address in a web direct or channel message
renders as an explicit **Open in Pages** button with a confirmation dialog; it never fetches
automatically. Android and the CLI still use copy-and-paste.

Author, fetch and publish from the CLI:

```sh
openmesh-cli pages validate content/pages/fixtures/text-site
openmesh-cli pages pack content/pages/fixtures/text-site --out /tmp/site.ompb --profile MEDIUM_FAST --region EU868
openmesh-cli pages publish /tmp/site.ompb --yes
openmesh-cli pages browse om://<site-key>/index
openmesh-cli pages fetch om://<site-key>/index --peer <node-id>   # explicit flow-C pull, then render
openmesh-cli pages serve content/pages/fixtures/text-site        # loopback authoring preview
openmesh-cli pages catalog list                                  # unverified public hints
```

Publishing asks a running bridge to sign with its node identity; the seed never leaves the bridge.
Images are supported in v0.9+ bundles and load only after an explicit tap. **Mirroring** (fetching
configured public HTTPS pages into a labelled, text-only copy) is implemented in v1.1.0 for the
next release but is **off by default** (`enabled=false`), one mirror site with up to four pages,
and in v1.1.0. An operator opts in through the CLI or the authenticated REST routes; leave it
off until the external security review signs off:

```sh
openmesh-cli pages mirror status
openmesh-cli pages mirror add --id local-news \
  --source-url https://example.org/news --allow-host example.org \
  --operator "My mesh" --yes      # add --enable only after the review signs off
openmesh-cli pages mirror refresh local-news --yes
```

The mirror site is signed with a dedicated mirror key and starts with a visible **Mirrored copy**
label naming the source host and operator; **Checked** on a mirror proves the mirror key signed
it, not that the source authorised or still agrees with the copy.

**Trade-off:** pages cannot run JavaScript, forms or remote images. The Android app can fetch,
cache, verify and show mesh pages plus unverified Public Mesh catalog hints in v1.1.0, but it
still has no bridge REST client (so no bridge-connected catalog, mirror status or settings), no
page image fetching or display, no passive page-block ingest or page serving, and peer discovery
is limited to engine-known nodes with no device QA yet. Page airtime is a computed estimate until
the field report exists. **Next step:** [pages guide](pages.md) ·
[help: pages and sites](../../content/help/pages.md).

## 9. Identity backup and restore

Open **Settings → Identity backup** (under **Identity** in advanced mode), choose **Export**, enter
a strong passphrase twice, and store the downloaded `.ombk` file offline. Restore is deliberate:
pick the file, enter the passphrase, type `RESTORE`, then **restart the bridge** — the running
process keeps the old identity until it restarts, and the card shows the incoming node id.

The API equivalents are `POST /api/identity/backup` with
`{"confirm":true,"passphrase":"…"}` and `POST /api/identity/restore` with
`{"confirm":true,"passphrase":"…","backup":"<base64 envelope>"}`. Keep the backup and passphrase
in separate places; anyone with both owns your identity.

**Trade-off:** the backup contains only the 32-byte identity seed — not messages, contacts,
channels or page caches. There is no recovery service. The format is implemented but not externally
reviewed yet. **Next step:** [restore runbook](../operations/identity-restore.md) ·
[identity backup contract](../design/identity-backup.md).

## 10. AI agents and MCP

The bridge ships a 33-tool MCP server over stdio (17 read + 16 write; 32 tools in v1.1.0). Print a
paste-ready config for your client:

```sh
openmesh-bridge mcp                                  # stdio JSON-RPC server
openmesh-cli agent config --client claude            # claude | cursor | dsh | generic
openmesh-cli agent prompt --tier beginner            # live-state system prompt
openmesh-cli agent activity --limit 20               # what did the agent do?
```

Remote MCP over HTTP is opt-in: create `<data-dir>/mcp-http.json` with `"enabled":true` (disabled by
default; `/mcp` returns 404), keep it on loopback or a tunnel, and use
`openmesh-cli agent config --transport http --url http://127.0.0.1:8787/mcp`. It is read-only by
default; writes are audited and attributed to `agent:<name>`. Webhook **gateways** are also opt-in
and break end-to-end encryption for the bridged leg.

Page and mirror tools added in v1.1.0: `openmesh_pages_catalog` returns unverified Public Mesh
catalog hints, `openmesh_pages_mirror` reads mirror policy/state metadata, and
`openmesh_pages_mirror_refresh` requests a refresh only with `"confirm": true`. They do not
bypass read-only mode or the normal confirm gates.

**Trade-off:** an agent with write access has control of your node. Start read-only, read the
activity log, and never expose `/mcp` on the public internet. **Next step:**
[MCP reference](../agents/mcp.md) · [remote operations](remote-operations.md).

## 11. Backbone and remote operations

A backbone is an always-on bridge that links distant meshes over an authenticated TCP relay:

```sh
openmesh-bridge backbone --data-dir ~/.openmesh        # first run prints token, firewall and unit hints
openmesh-bridge join 'openmesh://backbone?host=mesh.example.org&port=9443&token=…&node=…'
openmesh-bridge install-service --backbone              # keep it running across reboots
openmesh-cli backbone info                             # mode, peers, totals
openmesh-cli backbone peers                           # who is connected
```

The web panel at `/backbone` shows peers, traffic and store-forward counters and can rotate the
token. OBB/1 is the default. OBB/2 mutual authentication is available behind
`--protocol v2|auto`, but it is experimental, not externally reviewed, and **must stay off by
default**. For exposure, prefer WireGuard/Tailscale or Openflare; never expose the API/panel.

**Trade-off:** OBB/1 is authenticated transport, not end-to-end transport encryption — use a
VPN/TLS wrapper on hostile networks. A backbone sees ciphertext and metadata but can drop or delay
traffic. **Next step:** [backbone deployment](../operations/backbone-deployment.md) ·
[exposure guide](backbone-exposure.md).

## 12. Android

The Android app is a standalone client: the Rust engine runs on the phone, and the radio is a BLE or
USB companion pipe. Install the APK from the release, then follow onboarding (role → country/name →
**Secure my node**) and pair the radio on the Radio screen.

```sh
adb install openmesh-v1.1.0-android-debug.apk
```

The foreground service keeps the mesh alive; notifications open the right thread. Media, QR
invites, the map and the offline help corpus are included. The app is sideload-only (no Play
Store/F-Droid yet).

**Pages on Android (in v1.1.0, in v1.1.0).** Open **Pages**, type an `om://` address
(or choose **Example site**), and press **Open**. A saved page opens with no radio use. An
uncached page or site is fetched explicitly over the mesh from a peer the app knows about: it
asks for the signed manifest and one page block, verifies them with the Rust core, and saves the
verified bytes on the device. The cache defaults to 64 MiB global, 1 MiB per site and 1,024
sites with LRU eviction; private/session-only copies are not persisted. The screen also shows
**Public Mesh catalog hints** with an **UNVERIFIED HINT** badge — choose **Open** to verify one —
shows mirror provenance from the signed manifest, and has **Clear saved pages** and **Clear
catalog hints** actions. Failures are typed (no peer, no answer, rate limited, failed check,
rollback/equivocation, unsupported format) and a saved verified copy stays visible.

Remaining gaps: no bridge REST client (so no bridge-connected catalog, mirror status or
settings), no page image fetching or display (the asset cache API exists), no passive page-block
ingest (only explicit fetch plus catalog), no serving of cached pages to other peers, peer
discovery limited to engine-known nodes, and no device/instrumentation QA yet. Message `om://`
links are web-only; copy the address.

**Trade-off:** releases carry a debug APK and, unless the owner configures the Android keystore, an
unsigned release APK; a verified signed release APK is owner-gated. Device/emulator QA is still
an owner gate. **Next step:** [Android README](../../apps/android/README.md) ·
[help: pages and sites](../../content/help/pages.md).

**iOS (planned, not available yet).** There is no iOS app, TestFlight build or App Store listing.
A native SwiftUI client over the shared Rust engine with a BLE companion link is planned for v1.2
([ADR 0021](../adr/0021-ios-client.md)), owner-gated on a Phase 0 feasibility spike, the Apple
Developer Program, the Xcode.xip/Apple SDK licence question, the AGPL/App Store legal decision and
real-device QA. Until then, the web PWA runs in iOS Safari where a bridge is reachable, but Safari
has no Web Bluetooth and iOS gives a web page no background mesh, so it cannot replace a phone
companion app. See the [roadmap](../ROADMAP.md#v12--ios-client-swiftui--uniffi--ble).

## 13. Troubleshooting map

Run these first; they separate a bridge problem from a mesh problem:

```sh
openmesh-bridge --version
curl -fsS http://127.0.0.1:8787/api/health
TOKEN=$(cat ~/.config/openmesh/bridge-token)
curl -fsS -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8787/api/status | jq .radio
openmesh-cli stats
```

| What you see | Go to |
| --- | --- |
| `command not found`, connection refused, 401, blank page | [troubleshooting §2](troubleshooting.md) |
| No radio, no nodes, one-way link, weak signal | [troubleshooting §3](troubleshooting.md) · [radio help](../../content/help/radio-and-region.md) |
| Message stuck on one tick, no offline delivery | [messaging help](../../content/help/messaging.md) · [store-and-forward](#5-messaging-and-channels) |
| Image/voice too slow or refused | [media help](../../content/help/media.md) · [media tiers](../design/media-tiers.md) |
| Page will not open, fails its check, or no peer answers | [pages guide §8](pages.md) · [pages help](../../content/help/pages.md) |
| Page link in a chat, Android pages, or mirror setup | [pages guide](pages.md) · [help: pages](../../content/help/pages.md) · [Android README](../../apps/android/README.md) |
| Agent 401, MCP 404, gateway silent | [remote operations §9](remote-operations.md) · [MCP reference](../agents/mcp.md) |
| Backbone peers cannot connect | [backbone deployment](../operations/backbone-deployment.md) · [exposure](backbone-exposure.md) |
| Lost identity or failed restore | [identity restore](../operations/identity-restore.md) |
| Duty-cycle warning or legal limit | [regulatory guide](regulatory-and-emergency.md) · [help](../../content/help/regulatory-and-emergency.md) |

For a full symptom → check → fix playbook: [troubleshooting guide](troubleshooting.md).
**Next step:** [help: when something is broken](../../content/help/troubleshooting.md).

---

## Where to go next

* [Capability matrix](../FEATURES.md) — what is shipped, opt-in, experimental or missing.
* [Quick start](../QUICKSTART.md) — the printable 10-minute path.
* [Install guide](../INSTALL.md) — platforms, services, upgrades and uninstall.
* [Flashing guide](flashing.md) — board-by-board firmware and recovery.
* [Pages guide](pages.md) — authoring, publishing, cache and limits.
* [Help corpus](../../content/help/index.json) — the same topics the app serves offline.
* [FAQ](faq.md) · [glossary](../glossary.md) · [troubleshooting](troubleshooting.md).
* [Roadmap](../ROADMAP.md) — what is intentionally deferred.
* [iOS plan](../ROADMAP.md#v12--ios-client-swiftui--uniffi--ble) · [ADR 0021](../adr/0021-ios-client.md)
  — planned, not built; explicit non-goals for the first release.
