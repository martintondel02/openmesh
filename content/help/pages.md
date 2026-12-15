# Pages and sites

**Mesh sites** are small pages you can read over the radio, without a web browser and without a
connection to the internet. They are made for text that needs to travel: trail notes, a club
noticeboard, a field guide, a status page for a repeater. A page you have already opened is saved
and opens again instantly, even when the radio is off.

## What it is

A **mesh site** is a set of short pages plus a **page manifest** — a signed list that says which
pages exist, which version they are, and what each page's bytes should hash to. The whole site is
identified by a **site key**.

* **A page** is a list of simple blocks: headings, paragraphs, bullet or numbered lists, quotes,
  tables, code, links, dividers and callouts. There are no stylesheets and no scripts.
* **The site key** is the site owner's public signing key: 32 bytes, written as 64 lowercase
  hexadecimal characters. It is not the same as a node id, and a site can outlive the node that
  published it.
* **The address** is `om://<site-key>/<page>`. Without a page path it opens the site's start page
  (`index`). Addresses work only inside OpenMesh; your normal browser cannot open `om://`.
* **Discover** on the Pages screen lists sites announced on the public mesh. Those rows are only
  **hints**: anyone can announce a title, so nothing is downloaded until you choose **Open**, and
  the site's signed manifest is what proves it. The **Sites** tab lists pages already saved on this
  device, plus a bundled example site in demo mode.
* **A mesh site is not a website.** It cannot run JavaScript, load CSS, fonts, iframes, forms or
  remote images, or follow you with trackers. The app draws the blocks with its own design. Web
  links inside a page stay inert text; only same-site pages and other `om://` addresses can be
  opened, and only after you act.

## Read a page

1. Open **Pages** in the navigation rail, or press the `om://` button in the top bar.
2. Type or paste the full address, for example `om://<64-character site key>/about`, and press
   **Open**. You can also pick a site from the catalog. Nothing loads until you do this.
3. If the page is already saved on this device, it opens immediately with **no radio use**. In the
   web client, if it is not saved, the app asks your bridge; a page the bridge already has comes
   back without using the radio. If neither has it, the reader offers **Fetch over radio** (see
   below). On Android, pressing **Open** checks the phone cache first and then explicitly asks a
   node it knows over the mesh.
4. A same-site link opens that page; a link to another `om://` site asks for confirmation first and
   stays inside OpenMesh. An external web link is blocked and labelled; mesh pages never open
   websites.
5. The strip above the page shows **From site <short key>**, whether the copy is **Checked**, and
   whether it is saved or was fetched a moment ago. The full key and the block details are in **Site
   info** (advanced mode shows more).

## Fetching a missing page over the radio

A saved page costs no airtime. A page that is not saved yet has to cross the mesh:

* **Web:** open the full address. If your bridge has no copy, the reader shows **Fetch over
  radio**. Pick a known node that may have it and press the button. Nothing is sent until you do;
  progress is shown while the bridge asks for the signed page list (manifest) and then the page,
  waits up to **20 seconds** for an answer, and checks what comes back before showing it.
* **Android:** type the address on the Pages screen and press **Open**. The app checks its own
  cache, then asks a node the engine already knows, verifies the answer with its Rust core and
  saves the page on the phone. The fetch starts only from that **Open** action and never follows
  links. If no peer answers, choose another known peer from the retry row or wait for an announce.
* **CLI:** `openmesh-cli pages fetch om://<site-key>/<page> --peer <node-id>`. `pages browse`
  only reads what the bridge already has; its error points you at `fetch`.

The serving node answers only for public sites it has, from its cache, at most **one request per
second** and **60 requests per minute per sender**. Private sites are never served. A failed or
missing answer never replaces a saved copy, and nothing is prefetched, crawled or fetched
automatically.

## Opening a page from a message

In the web client, a message that contains a full `om://<64-hex-site-key>/<page>` address shows
that address as an **Open in Pages** button, in direct messages and channels. Pressing it asks you
to confirm opening the mesh site first; only then does the Pages screen open. It never fetches or
opens anything on its own, and opening the link costs no airtime until you later choose **Fetch
over radio**.

Partial or malformed `om://` text and short display keys stay plain text. Android and the CLI do
not turn message text into links yet: copy the address into the Pages screen or a `pages` command.

## Discover a site

1. Open **Pages** and choose the **Discover** tab. Each row shows the announced title, a short site
   key, version, page count and size, and an amber **Unverified hint** badge.
2. Choose **Open** when you want the site. Only then does OpenMesh fetch its signed manifest and
   start page: the badge changes to **Checked** once the site key, signature and page hashes
   verify. A hint can never make a page "checked" on its own.
3. If a hint looks uninteresting or unsafe, choose **Hide** (restorable) or **Block** (filtered;
   you can unblock later). Both lists stay on this device.
4. **Refresh** asks the bridge for fresh hints; **Clear bridge catalog** removes the bridge's hint
   list but leaves saved pages and cached sites alone.
5. With no bridge, Discover shows hints already received this session and offers the address bar
   as a way in. If nothing has been announced yet, you can still open an address — a site does not
   have to be discovered to work.
6. On Android, Public Mesh catalog hints appear on the Pages screen with an **UNVERIFIED HINT**
   badge. Choose **Open** to verify one; the hint itself is never provenance. The app keeps only
   hints received on the Public Mesh channel, and **Clear catalog hints** removes them.

## What "checked" means

Before a bridge stores a site, or an Android phone renders one, it checks the **signature** on the
page manifest against the site key in the address, then checks a **fingerprint** of every page
block against the signed list. A saved copy is checked again when it is read. If the signature,
the key or a fingerprint does not match, nothing from that copy is rendered.

**Checked** therefore means: *this content was signed by this site key and every page matched its
hash*. It does **not** mean the content is true, safe or official. A key proves authorship, not
good intentions. Compare the short key with the site owner if it matters — the full key is in
**Site info**, and only the full form is accepted in an address.

Version rules are also enforced. A bridge or phone will not silently replace your saved copy with
an older version (a rollback), and if a site publishes two different manifests with the same
version number it refuses both rather than choose one. The "site says updated …" date is the
author's claim, not a timestamp the network verified.

## Mirrored pages (opt-in, off by default)

A **mirrored page** is a copy of one public web page, converted by a bridge into a text-only mesh
page and published as its own small site. It is not the source website and it is not signed by the
source: the bridge signs the copy with a **separate mirror key**, and the page carries the source
host and the mirror operator as visible provenance.

* **The label is mandatory.** A mirrored page starts with a "Mirrored copy" callout naming the
  source host and the operator; newer clients also show the signed provenance in **Site info**.
  Older clients that do not understand the extra metadata still show the callout, so the page is
  never presented as authored content.
* **"Checked" on a mirror means signed by the mirror key** and every block hash matched. It does
  **not** mean the source is official, correct, current or safe. The source may have changed or
  disappeared, so a mirror can be out of date; the operator controls when it is refreshed.
* **It is off by default.** A bridge operator must enable mirroring and list the exact HTTPS URLs,
  using `openmesh-cli pages mirror status|add|remove|refresh` or the authenticated
  `/api/pages/mirror*` routes; readers cannot turn it on. There is no crawl, no link following and
  no reader-triggered fetch. It is limited to one mirror site and at most four pages, text only
  (no images, JavaScript, forms, CSS or SVG), with quotas and a takedown/purge path.
* **It is not in v1.0.2.** Mirroring is implemented on `main` for the next release behind
  `enabled=false`; it stays off until an external security review signs off. A mirror is not a
  general web proxy, a search engine or a guarantee that a copy cached by someone else disappears
  when the operator removes it.

You read a mirrored page exactly like any other mesh page. If you do not trust the operator, do not
open their mirror — the source URL is displayed as text, not as a clickable link, and OpenMesh will
not open the regular web from a mesh page.

## First read, saved copy and cost

Reading a saved page costs **0 airtime**. That is the point of the cache: navigation is instant and
works offline.

The first time a page arrives, it has to cross the radio (or be published directly to your local
bridge). Two things travel: the signed manifest and the page document. At the default
`MEDIUM_FAST` profile a full 240-byte frame occupies the channel for **611 ms**, so a typical first
open — a manifest of up to 1 KiB plus an index page of up to 2 KiB — is about **14.7 s of channel
time** (computed estimate, before retries). That is shared with everyone nearby, which is why pages
are small, prefetching is not automatic, and only the page you open is fetched.

A site published to your own bridge is already local: readers on that bridge use no radio to open
it. Pulling an uncached site from a peer over the radio costs the same kind of airtime as any other
resource; see the advanced notes and the author guide.

## Publish a site

Publishing is a three-step authoring job. The long-form guide is `docs/guides/pages.md` in the
repository; the format contract is `docs/design/pages.md`, and the schema and checked-in example
live in `content/pages/`.

1. **Validate** the source directory. This is offline: no bridge or network is contacted.

   ```sh
   openmesh-cli pages validate content/pages/fixtures/text-site
   ```

2. **Pack** it into a signed `.ompb` bundle. `--profile` and `--region` set the transport cap the
   pages must fit.

   ```sh
   openmesh-cli pages pack content/pages/fixtures/text-site \
     --out /tmp/text-site.ompb --profile MEDIUM_FAST --region EU868
   ```

3. **Publish** the bundle to your bridge. Publishing is a write, so it asks for confirmation;
   `--yes` skips the prompt for scripts.

   ```sh
   openmesh-cli pages publish /tmp/text-site.ompb --yes
   ```

Add `--api`, `--token` or `--token-file` before `pages` if the bridge is not at the default
`http://127.0.0.1:8787`. The CLI also has `pages sites` (list the bridge's sites), `pages browse
<address>` (render a cached page as terminal text) and `pages cache` / `pages cache clear --yes`
(show or clear the bridge cache).

**Where the signature comes from.** For a real site, `pages pack` asks a running bridge for its
authoring site key (`GET /api/pages/authoring-key`) and for a signature over the page list
(`POST /api/pages/sign`). The bridge signs with its node identity; the secret never leaves the
bridge, and the CLI never reads an identity file or seed. Start the bridge first, or point the
command at it with `--api`/`--token`. The checked-in fixture path instead uses the `test_key` in
`site.json` so tests can run offline; that key is public and must never sign a real site.

**Public and private sites.** `openmesh-cli pages publish` publishes a **public** site: the bridge
keeps it, can serve it to peers, and it can be cached by other nodes. A private site is published
through the REST API with `"public": false`; it is kept only for the current bridge session by
default and is never served to peers. Private pages still open on the bridge that has them until
the bridge restarts or the cache is cleared. Operators can opt in to keeping private sites on disk
with the `pages.cache_private` setting.

## Advanced notes

### Address and format limits

* The site key must be the **full** 64 lowercase hex characters; uppercase input is normalised,
  short keys are display-only.
* A page path is 1–64 bytes of `/`-separated segments. Each segment is 1–32 characters from
  `[a-z0-9._-]` and may not start with `.`; there are no empty segments, `..`, percent-encoding,
  query strings or fragments. The longest valid address is 135 characters.
* A page uses format version 1. A reader that does not implement that version refuses the page
  instead of guessing; unknown *blocks* are skipped and counted, and the rest of the page still
  renders. Block fingerprints are SHA-256 hashes of the exact transported bytes.
* Images are supported in v0.9 and later bundles as content-addressed blocks. The page names the
  image and MIME in its asset list; the reader shows a placeholder until you tap **Load image**,
  and the page stays readable if the bytes are not cached.

### Cache quotas and clearing

The bridge's durable page store defaults to **64 MiB global**, **1 MiB per site**, and **1 024
sites**, with least-recently-used eviction. Locally published/pinned sites are exempt from LRU
eviction up to **25 %** of the global quota. These are product defaults, not measurements.

Operators change them through the authenticated config API (`PATCH /api/config`), nested under
`pages`; the values persist in the bridge's config record:

```json
{"pages":{"max_bytes":67108864,"per_site_bytes":1048576,"max_sites":1024,"cache_private":false}}
```

`pages cache` shows the bridge's current bytes, sites, blocks, quota and evictions.
`pages cache clear --yes` (or `DELETE /api/pages/cache` with `{"confirm":true}`) removes every cached
page, manifest and the session-private area. A confirmed factory reset also clears the page store.

The web app keeps a second, smaller cache on the device: up to **32 sites**, **128 KiB per site** and
**512 KiB total**, with LRU eviction. **Clear saved pages** on the Pages screen clears only that
device cache; it does not clear the bridge's copy. Private pages are held in memory for the session
and are never written to disk.

### Explicit pulls (flow C)

The bridge can fetch an uncached site from a **known node** when a client asks explicitly, using
`GET /api/pages/sites/<key>?fetch=1&peer=<node-id>` or the page route with the same query. It never
crawls, never prefetches and never follows links on its own. The serving node answers only for
public sites it actually has, at most **one request per second per sender** and **60 requests per
minute per sender**; the requester times out after **20 s**. Private sites are never served. Flow-C
control messages are hidden from chat.

On `main` for the next release, the web reader's **Fetch over radio**, the CLI `pages fetch` and
the Android app start this pull explicitly; a message `om://` link only opens Pages after
confirmation and never fetches by itself. The MCP `openmesh_pages_get` tool still reads cached
pages only, and `openmesh_pages_catalog` returns unverified hints.

### Troubleshooting

| What you see | Likely cause | What to do |
| --- | --- | --- |
| "This bridge has no saved copy of …" | The site was never published to this bridge, or the bridge lost its copy | Check the full 64-character address; press **Fetch over radio** with a known peer (web) or run `openmesh-cli pages fetch <address> --peer <node-id>`, then try again. |
| "This site's content failed its security check" | Signature, site key or block hash did not match; the copy was refused | Keep any saved copy shown below; ask the owner to re-publish and repack. Do not trust text from the failed copy. |
| "The copy you have is newer" | The node offered an older manifest version (rollback) | Keep the saved copy; ask the owner to publish a higher version. |
| "Two versions with the same number" | Same-version equivocation; the bridge refused both | Keep the saved copy and ask the owner to publish a clearly higher version. |
| "This page uses a block this app does not support" | The page has a newer block type | The rest of the page still works; update the OpenMesh app to read the new part. |
| "This page needs a newer version of OpenMesh" | The document's format version is newer than the reader | Update the app; the page is not rendered partially. |
| "This page is not saved yet" or "block_missing" | Neither the device nor the bridge has the page bytes | Reconnect the bridge, use **Fetch over radio** with a known peer (or `pages fetch`), or ask the owner to publish it to your bridge. |
| "No peer can be asked for this site" / "No answer from this peer" (Android) | No node the engine knows is online, or the chosen peer does not have the page | Wait for an announce, choose another known peer from the retry row, or open it where it is cached. A saved verified copy stays visible. |
| "This bridge cannot serve mesh sites yet" | Bridge is older than the pages feature (v0.8) or it is absent | Update the bridge, then retry. |
| "No space" / quota or eviction messages | Page store is at its global or per-site quota | Clear the bridge cache with `pages cache clear --yes`; raise `pages.max_bytes`/`pages.per_site_bytes` in the config API if the disk allows. |
| `pages pack` says the bridge authoring key is unavailable | No bridge is reachable at `--api`/`--token`, or the token is wrong | Start the bridge, then retry `pages pack` with the correct `--api` and token. Production signing uses the bridge identity; never put a real seed in `site.json`. |
| An image is only a placeholder | The image block is not loaded until you tap **Load image**; the bridge may not have the bytes cached | Tap **Load image**; if the bridge cannot serve it, the page text and links still work. The placeholder costs no airtime. |
| A link in an Android or CLI chat message will not open Pages | Message links are web-only on `main` | Copy the address into the Pages address bar or a `pages` command. In the web client the link is an explicit **Open in Pages** button with a confirmation dialog. |

## Related topics

[Install OpenMesh](install.md) · [Security and privacy](security.md) · [When something is
broken](troubleshooting.md) · [Glossary](glossary.md)
