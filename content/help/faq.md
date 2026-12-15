# FAQ

Short, honest answers to the questions people ask after their first mesh. If a question needs more
than a paragraph, it links to the topic that explains it.

## What it is

OpenMesh is a local-first mesh networking stack: a bridge daemon, a web app, optional radios, and a
local MCP server so AI agents can help operate it. It is not a hosted messaging service and it has
no accounts.

## Why it matters

Most "mesh apps" are either demos or require a company's servers. OpenMesh is designed to keep
working when the internet does not, while still letting you connect distant meshes through a
self-hosted backbone and automate routine work with an agent.

## Quick start

New here? Read [Your first mesh in 10 minutes](getting-started.md) first. The shortest path is:

```sh
# install
curl -fsSL https://github.com/martintondel02/openmesh/releases/latest/download/install.sh | sh
# try it with no hardware
openmesh-bridge --demo
# open http://127.0.0.1:8787
```

Then press **Secure my node** and invite someone to your channel.

## Advanced notes

### Product and scope

**Is OpenMesh a replacement for WhatsApp/Signal?**
No. It is a radio mesh and local-first network for places and situations where infrastructure is
missing or untrusted. It can carry text, positions, small images and voice notes over very slow
links; it is not a high-bandwidth chat app.

**Does it need the internet?**
No for local radio meshes. A backbone (optional) needs a public TCP port or a VPN so distant
meshes can connect.

**What can it do today, and what is still missing?**
It carries encrypted text and channels, small images and voice notes, positions and a live map,
signed mesh pages, offline store-and-forward delivery and a backbone link, with an Android and a
web client. It does **not** yet have an external security audit, cross-session forward secrecy, a
dated real-radio field report, a signed release APK, or WASM apps/feeds/forms. OpenWeb mirroring
is implemented on `main` for the next release but is opt-in and off by default (not in v1.0.2)
pending external review, and there is no iOS app or app-store listing. Android still lacks
bridge-side page features, image fetching and page serving. The repository's
`docs/FEATURES.md` keeps the full list.

**Is OpenWeb mirroring available?**
Mirroring is an operator feature, not something a reader turns on: a bridge can fetch a small list
of public HTTPS pages, turn them into text-only mesh pages and sign the copy with a separate mirror
key. It is **off by default**, limited to one mirror site and at most four pages, and clearly
labelled "Mirrored copy" with the source host and operator. It is implemented on `main` for the
next release; it is not in v1.0.2, and the default will not change until an external security
review signs off. No crawling, JavaScript sites, images or public mirror directory.

**Is there a mobile app?**
Yes, Android is a standalone client: the Rust engine runs on the phone and the radio is a BLE or
USB companion. Releases carry a debug APK and, unless the owner configures the Android keystore, an unsigned
release APK (sideload only; no Play Store/F-Droid listing); a verified signed release APK is
owner-gated. The web client is installable as a PWA, and a
Tauri desktop shell exists in the source tree. There is no iOS app.

**Can Android read mesh pages?**
Yes, on `main` for the next release. The Pages screen opens `om://` addresses, opens saved pages
from its own cache, explicitly fetches uncached pages over the mesh, and checks what arrives with
its Rust core before showing it. It also lists Public Mesh catalog hints with an **UNVERIFIED
HINT** badge and shows mirrored-copy labels. It still lacks a bridge connection for bridge-side
catalog/mirror/settings, page image fetching and page serving, and peer discovery is limited to
nodes the engine already knows. See [Pages and sites](pages.md).

**Is it free/open source?**
Yes, AGPL-3.0. You can self-host, modify and audit it; the repository's ADR 0008 records the licensing
rationale.

**Can I run my own backbone?**
Yes — that is the point. See [Run a backbone](backbone.md). It needs a small VPS/Raspberry Pi and
one open TCP port (or a WireGuard/Tailscale network).

### Identity and security

**What happens if I lose my phone/laptop?**
You lose that node's identity and local history unless you backed up `identity.key` and the data
directory. There is no account recovery. See [Security and privacy](security.md).

**Can the backbone read my messages?**
No. Payloads are end-to-end encrypted; the backbone relays ciphertext and sees metadata. It can,
however, drop or delay traffic, so trust your operator (or run your own).

**Is the radio traffic encrypted?**
Message bodies and resources are encrypted. Radio headers and timing are public, as with any
radio. An OBB/1 backbone is authenticated but its TCP leg is plaintext; OBB/2, which encrypts and
mutually authenticates the session, is opt-in, off by default and not externally reviewed. Use a
VPN/TLS wrapper for OBB/1 on hostile networks.

**Is OpenMesh audited?**
No. There has been no external security review of OMP/1, OBB/2, the identity backup format or the
mirroring sanitizer. That is why the project says "engineering-complete, review pending" rather
than "audited" or "recommended for real use". The scope a reviewer would cover is the
`docs/operations/security-review-packet.md` file in the repository.

**What does "verified contact" mean?**
You compared the contact's fingerprint/key out of band. It means the key has not silently changed;
it does not prove a legal identity. See [Contacts and identity](contacts-identity.md).

**Can a channel member impersonate another?**
They can copy a display name, but channel messages are signed by node identities, so the
signature/node id reveals the real sender. Compare node ids for important decisions.

**Is there forward secrecy?**
Not across sessions in OMP/1. Direct messages use static-ECDH-derived keys and channels use a
shared key, so a recovered identity seed can decrypt captured direct messages. OMP/2 ratchets are
planned; per-session forward secrecy exists only in the opt-in OBB/2 backbone transport. Re-create
a channel if a member leaves and you need a clean break.

**Can I use my own radio hardware?**
Supported LoRa boards and companion/Bluetooth radios are documented in the repository's hardware
docs. `--serial <port>` requires a build with the `real-serial` feature.

### Mesh behaviour

**Why does a message show one tick?**
It was transmitted but not acknowledged. The recipient may be offline, out of range, or no
store-capable relay is around. See [Messages, delivery and offline mail](messaging.md).

**How far can it reach?**
Line of sight, typically a few kilometres with a good antenna at `MEDIUM_FAST`, more with slower
profiles and elevated repeaters; much less in cities or valleys. Repeaters matter more than
power.

**Why is my image taking minutes?**
Slow radio profiles and duty-cycle limits. A 5 KiB image is ~18 s at `MEDIUM_FAST`, ~6 minutes at
`LONG_SLOW`, plus relays. See [Images and voice notes](media.md).

**Can I send files?**
Small attachments work through the same chunked resource transfer, but radio is not a file
transport. Prefer text and small images.

**Do all nodes need the same settings?**
Same region and profile, yes; otherwise they cannot hear each other. Other settings (name, role,
position) can differ. See [Radios, regions and airtime](radio-and-region.md).

### Agents and API

**What can an AI agent do with my node?**
Read status/messages/nodes and, if not read-only, send messages, share position, change config and
manage backbone settings. It never gets your identity seed or PSKs (except one-time outputs).
See [Use your AI agent](agents.md).

**Is it safe to let an agent write?**
Use read-only mode unless needed, name the agent, review Activity, and keep the API token local.
Destructive tools require confirmation.

**Can I use the API without an agent?**
Yes: `GET /api/openapi.json` documents every REST route; the CLI (`openmesh-cli`) wraps common
operations; the WebSocket API is documented in the repository.

**Why did my agent suddenly get 401?**
The bridge token was rotated or the token file moved. Update the agent's env/config and restart
it.

### Troubleshooting and support

**Where are the logs?**
The bridge logs to stderr (journald when run as a service). Run with `--log debug` for detail.
See [When something is broken](troubleshooting.md).

**Where do I report a bug?**
The repository's GitHub issues, with version, OS, bridge mode (demo/sim/radio), health/status output
and redacted logs.

## Troubleshooting

| Question | Answer |
| --- | --- |
| "Install failed: checksum mismatch" | Corrupt download or wrong mirror — re-download; never bypass verification. |
| "Port 8787 in use" | Another bridge is running; stop it or use `--listen 127.0.0.1:8788`. |
| "Browser blank" | Web bundle missing or `--serve-web` wrong; reinstall the web asset. |
| "Panel 401" | Paste `~/.config/openmesh/bridge-token` into Settings → Bridge. |
| "No radio detected" | Check cable/permissions/serial feature; demo mode has no physical radio. |

## Related topics

[Glossary](glossary.md) · [Security and privacy](security.md) · [Troubleshooting](troubleshooting.md) ·
[Your first mesh in 10 minutes](getting-started.md)
