# Release runbook

This is the human/owner runbook for cutting an OpenMesh release. The tooling in
`scripts/release.py` and `scripts/check_versions.py` is deliberately read-only by default,
stdlib-only and offline: it edits version surfaces and prints the git/tag commands, but it never
runs a git write command, never tags, pushes or publishes, and never talks to the network.
`cargo metadata --offline` is the only build-tool subprocess used by `release.py`.

> **Agents do not release.** `AGENTS.md` and `AI-POLICY.md` reserve tag, push, publish, approval and
> release decisions for the human owner. An agent may draft the version bump, but the human reviews
> every diff and runs the commands in this document.
>
> **Current state:** **v1.1.1** (2026-12-17) is the latest tagged release — the hardware-QA
> hardening release (nRF52 BLE-disconnect reset, long-text/page transfers between phone and bridge,
> first-contact delivery, radio self-recovery, Android radio preference) on top of v1.1.0's OpenWeb
> completion. The version surfaces, counts, CHANGELOG and ROADMAP are finalised at tag time.

---

## 1. What the tooling does and does not do

`scripts/release.py` updates the version surfaces that every previous manual cut touched:

* `Cargo.toml` (`[workspace.package] version` and internal `openmesh-*` dependency pins);
* `Cargo.lock` (refreshed with `cargo metadata --format-version 1 --offline` on `--write`);
* `apps/web/package.json`, `apps/web/src-tauri/Cargo.toml`, `apps/web/src-tauri/tauri.conf.json`;
* `apps/android/app/build.gradle.kts` (`versionName` and an incremented `versionCode`);
* `firmware/lib/openmesh/library.json`, `firmware/platformio.ini` (`-DOM_FW_VERSION`);
* `llms.txt`, `README.md` (banner, “What you get today”, feature-status heading, APK filename);
* `docs/ROADMAP.md` (status line, last-updated date, Today version, measured counts);
* `docs/api/openapi.json` (`info.version` and the version in `info.summary`);
* `docs/assets/roadmap.svg` (description, current-release badge and latest lane label);
* `apps/web/src/components/layout/Shell.tsx`, `apps/web/src/lib/mock/data.ts`;
* optionally `CHANGELOG.md` with `--changelog-section`.

It **does not** invent release-note content, test counts, headlines or “shipped” claims:

* test counts change only from explicit measured flags
  (`--rust-tests`, `--web-tests`, `--android-tests`, `--firmware-cases`,
  `--firmware-assertions`); otherwise the existing numbers are left alone and the script warns;
* the ROADMAP shipped row, Today paragraph body, mermaid milestone state, README “next” milestone and
  feature bullets are content, not version strings. The script warns when they need a human edit
  and never invents a claim;
* historical references stay historical: within the current-release files, README feature-status
  rows and ROADMAP shipped rows/milestones are allowed by explicit path+pattern entries in
  `scripts/check_versions.py`, not by ignoring whole files. CHANGELOG, ADR and guide/hardware
  documents are historical by contract and are not treated as current-version surfaces; `--json`
  lists that boundary.

`scripts/check_versions.py` derives the intended version from `Cargo.toml`, checks every current
surface (including `Cargo.lock`, OpenAPI and the SVG badge), scans for residual mentions of the
immediately previous release in current-release files, and exits non-zero on drift. It runs in the
CI `docs` job and in `scripts/check.sh`.

---

## 2. Owner-only gates that block a *full* v1.0 release

The version bump is the easy part. A **full** v1.0 announcement also needs the gates below. None of
them can be satisfied by this tooling, a green CI run, or a successful Release workflow:

1. **Field QA on real radios.** Dated field validation of range/profile/duty, text + ACK, media
   round-trip, store-and-forward through a repeater, backbone + Openflare, and the power budget.
   Simulator and demo-mode results are not field QA. Until the owner has this report, the honest
   status is “source + CI, field QA pending”, not “recommended for real use”. The plan, test
   matrix and dated report template are in [field-qa.md](field-qa.md).
2. **Android release keystore.** The Release workflow only builds a signed release APK when the
   `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and
   `ANDROID_KEY_PASSWORD` repository secrets are configured. Without them, CI produces a debug APK
   and at best an unsigned release APK. A v1.0 “reproducible signed release” claim requires the
   keystore and a verified signature, plus the owner's Play/F-Droid decision.
3. **External security review.** OBB/2 mutual authentication and sealed sessions, the identity
   backup/restore format and the storage-key migration still need external crypto/protocol review
   and owner acceptance. OBB/2 is experimental and never enabled by default. The ADR-0019 mirroring
   fetch client/sanitizer has its own external-review gate before `enabled=true`; until then it
   ships off. Findings must be triaged and fixed before a full v1.0 claim. The scope, artifacts,
   reviewer checklist and blocked claims are in
   [security-review-packet.md](security-review-packet.md).

Other owner decisions that are not automated: the OpenWeb mirroring activation review (ADR-0019 is
accepted; mirroring stays opt-in/`enabled=false` until the external review), the
composite-storage-key engine step (the delta wording was settled on 2026-12-15: changed content
100–800 B, signed envelope ≈1 KiB). The
release runbook does not override them.

If any of the three gates above is open, cut the release with an honest caveat (as v0.9.0 did) or
wait. Do not use the version bump to imply completion.

---

## 3. Preflight gates

Run these on the exact commit that will be tagged. A dirty or stale tree is not release-ready.

```bash
git status --short                 # must be empty
git log --oneline -5
git fetch origin                  # human network use; the tooling never fetches
git status -sb                    # main must be up to date with origin/main

./scripts/check.sh                # full local gate: fmt, clippy, tests, vectors, sim, web, docs
python3 scripts/check_versions.py # current release must be internally consistent
```

The CI `docs` job also runs `scripts/check_versions.py`, so a version-surface drift fails before a
tag. Confirm that CI is green in v1.1.0 for the commit you are about to release, and that the
previous tag (for example `v0.9.0`) is the version currently in `Cargo.toml`.

Do not proceed if a gate is red. Record environmental skips (no `pnpm`, no `git`, no Docker, no
radio hardware) explicitly in the release notes or the review thread; do not silently weaken the
gate.

---

## 4. Prepare release content before bumping versions

Do this as a separate, reviewable commit **before** running `release.py --write`. That keeps the
version commit empty of release-note invention, and lets the dirty-tree check work as intended.

### 4.1 CHANGELOG

* Finalize the `## [Unreleased]` entries: user-visible changes, protocol/API impact, migration or
  deprecation notes, known limitations.
* Do not claim a wire/vector change unless the spec and vectors changed. Protocol changes need
  `docs/architecture/PROTOCOL.md`, regenerated `protocol/vectors/` and a `PROTO_VERSION` note.
* `release.py --changelog-section` renames the section to `## [X.Y.Z] - YYYY-MM-DD`. If there is no
  `## [Unreleased]` and no dated target heading, it fails with guidance instead of guessing.
* Add a fresh `## [Unreleased]` after the release (the script warns but does not insert one).

### 4.2 ROADMAP

* Add a shipped row to §2 with the real date, headline and highlights.
* Update the Today paragraph **body** (not just its version), or replace it with the new release
  narrative.
* Update the mermaid dependency sketch: mark the released milestone done, move the “next”/`class`
  styling, and add the next milestone if appropriate.
* Update status line/date if the script is not doing it for you; the script handles the version and
  date fields only.
* Counts must come from the same measured run as README.

### 4.3 README

* Review the roadmap banner's “next” milestone and the “What you get today” bullets.
* Update feature-status rows if a capability changed, and keep historical rows (“✅ v0.9.0”)
  historical rather than relabelling an older release.
* Do not guess the APK filename; the script derives it from the version and the Release workflow's
  naming.
* Test counts are only changed by `release.py` when you pass the measured flags.

### 4.4 OpenAPI and other docs

* If routes or schemas changed, update `docs/api/openapi.json` and run
  `python3 scripts/check_openapi.py`; the release script only updates `info.version` and the version
  prefix in `info.summary`.
* Review status prose in `docs/hardware/boards.md`, `firmware/README.md`,
  `apps/android/README.md`, `docs/guides/pages.md`, `docs/design/pages-catalog.md` and the ADRs.
  Some of these intentionally describe the release that shipped a feature; do not rewrite history.
* Update `docs/ROADMAP.md` and any release-specific operations notes before tagging.

Commit the content changes (human):

```bash
git add CHANGELOG.md README.md docs/ROADMAP.md docs/api/openapi.json ...
git commit -m "docs: prepare the v1.0.0 release notes"
```

---

## 5. Run the version bump

### 5.1 Dry run first (default)

Set the measured counts from the same green CI/dev run before running the command; never guess.

```bash
# RUST_TESTS=... WEB_TESTS=... ANDROID_TESTS=... FW_CASES=... FW_ASSERTIONS=...
python3 scripts/release.py \
  --version 1.0.0 \
  --date 2026-12-16 \
  --changelog-section \
  --rust-tests "$RUST_TESTS" \
  --web-tests "$WEB_TESTS" \
  --android-tests "$ANDROID_TESTS" \
  --firmware-cases "$FW_CASES" \
  --firmware-assertions "$FW_ASSERTIONS"
```

The default is a read-only dry run. It prints a complete unified diff, a warning list and the exact
git/tag commands. It does **not** run `cargo metadata` in dry-run mode, so `Cargo.lock` is reported
as “would be refreshed”.

Before applying, confirm:

* every expected surface appears in the diff and no release-note content changed by accident;
* the target is higher than the current version (the script refuses a downgrade);
* the date is the intended UTC release date;
* counts are measured, not copied from an older release;
* the warnings about the ROADMAP shipped row/mermaid/Today body and README “next” milestone are
  addressed by your content commit or consciously accepted.

### 5.2 Apply

```bash
python3 scripts/release.py \
  --version 1.0.0 \
  --date 2026-12-16 \
  --changelog-section \
  --rust-tests "$RUST_TESTS" \
  --web-tests "$WEB_TESTS" \
  --android-tests "$ANDROID_TESTS" \
  --firmware-cases "$FW_CASES" \
  --firmware-assertions "$FW_ASSERTIONS" \
  --write
```

`--write`:

* applies the version edits;
* increments the Android `versionCode` by one (override with `--android-version-code N`, which must
  be greater than the current value);
* refreshes `Cargo.lock` with `cargo metadata --format-version 1 --offline`;
* rolls back `Cargo.toml`/`Cargo.lock` and stops if Cargo cannot refresh the lock or the lock still
  shows stale workspace members.

If the lock refresh fails because the registry cache is cold, run
`cargo metadata --format-version 1` once (network allowed for the human), then re-run the release
script. The script itself never uses the network.

A second run with the same target/date is a no-op; that is the idempotency check.

### 5.3 Dirty-tree policy

`release.py` refuses a dirty tree unless `--allow-dirty` is passed. The normal sequence is:

1. content changes committed;
2. version bump on a clean tree with `--write`;
3. review and commit the version bump.

Use `--allow-dirty` only when you have reviewed the tree and deliberately want the bump mixed with
other work. Never use it to bypass a dirty tree you have not inspected.

---

## 6. Human review before tagging

```bash
git status --short
git diff --check
git diff
python3 scripts/check_versions.py
./scripts/check.sh
```

Review the version diff for all surfaces:

* `Cargo.toml`, `Cargo.lock` and the Tauri manifests;
* web, Android, firmware, `llms.txt`, README and ROADMAP;
* `docs/api/openapi.json` and `docs/assets/roadmap.svg`;
* `CHANGELOG.md` (`## [Unreleased]` renamed and no accidental loss of entries);
* no credentials, tokens, seeds or personal data in the diff;
* no unexplained generated files (`target/`, `apps/web/dist/`, `apps/android/app/build/`).

Then commit the version bump:

```bash
git add -A
git commit -m "release: v1.0.0"
```

The commit and tag are human actions. Agents must not run them.

---

## 7. Tag and push

```bash
git tag -a v1.0.0 -m "OpenMesh v1.0.0"
git push origin main
git push origin v1.0.0
```

The annotated tag triggers `.github/workflows/release.yml` (it also supports manual
`workflow_dispatch` with a tag input). Do not move or re-point the tag after the workflow starts; a
re-run of a release needs a new patch version.

If you discover a problem between the tag push and publication, see §9 before deleting anything.

---

## 8. Verify the Release workflow and assets

1. Watch the workflow:

   ```bash
   gh run list --workflow Release --limit 3
   gh run watch <run-id>
   ```

2. The `publish-release` job needs `binaries`, `firmware`, `web` and `android`. Firmware is
   best-effort (`continue-on-error`) and may be absent; that is a hardware/build caveat, not a
   version-formatting failure.

3. Verify the release page and assets:

   ```bash
   gh release view v1.0.0
   gh release download v1.0.0 -D /tmp/openmesh-release
   cd /tmp/openmesh-release
   sha256sum -c SHA256SUMS.txt
   ```

   Expected assets (`<version>` is the tag without the `v`, e.g. `1.0.1`):

   * `openmesh-v<version>-linux-x86_64.tar.gz`, `-macos-arm64.tar.gz`, `-windows-x86_64.tar.gz`;
   * `openmesh-web-v<version>.tar.gz`;
   * `openmesh-v<version>-android-debug.apk` (and a release APK only when the keystore is
     configured);
   * firmware flash images when the best-effort matrix succeeded:
     `openmesh-t1000e.uf2`, `openmesh-rak4631_solar.uf2`, `openmesh-seeed_solar.uf2`,
     `openmesh-heltec_tracker-full.bin`, their `.sha256` sidecars and the nrfutil `-dfu.zip`
     files, all produced by `firmware/ci/package_images.sh`;
   * `install.sh`, `SHA256SUMS.txt`.

4. Smoke-test the binaries from the release, not just the workspace build. The binaries report
   their version with `openmesh-bridge --version` / `openmesh-cli --version`; the web bundle and
   `/api/openapi.json` `info.version` must match `v1.0.0`. If `aapt`/`apkanalyzer` is available,
   check the APK `versionName`/`versionCode`; otherwise record that the APK version was verified by
   filename and build log only.

5. Run a demo bridge from the installed release and check `GET /api/health` and
   `GET /api/openapi.json`. Do not use real radios or the owner's data directories for this smoke
   test.

6. **Flash artefacts are user-facing.** Confirm the three `.uf2` files and
   `openmesh-heltec_tracker-full.bin` are attached with their `.sha256` sidecars (the Firmware
   workflow runs the same packaging script on every build). Then dry-run the user path against the
   published assets:

   ```bash
   tools/flash/openmesh-flash --board t1000e --release v<version> --dry-run
   tools/flash/openmesh-flash --board heltec_tracker --release v<version> --dry-run
   ```

   and check the browser flasher's **latest** URLs resolve (it follows
   `releases/latest/download`, so no edit is needed per release). If any of this fails, fix and ship
   a patch release — a flashing link that 404s is a release defect.

7. If the signed APK or firmware assets are missing, state that in the release notes. A green
   `publish-release` job does not satisfy the owner-only field-QA, keystore or external-review gates
   in §2.

---

## 9. Rollback and cancellation

The version number is cheap; a moved tag or a false release claim is not. Prefer a new patch
release over rewriting a published tag.

### 9.1 Cancel a running workflow

```bash
gh run list --workflow Release --limit 3
gh run cancel <run-id>
```

Cancelling stops the job; it does not delete a partial GitHub release or tag. Check
`gh release view v1.0.0` afterwards.

### 9.2 Tag pushed, release not published

Human-only cleanup:

```bash
gh release delete v1.0.0 --yes          # if a draft/partial release exists
git push origin --delete v1.0.0          # remove the remote tag
git tag -d v1.0.0                        # remove the local tag
```

Then revert the version commit with a **new** commit (do not rewrite `main`) or roll forward to the
next patch version. Do not reuse `v1.0.0` for a different commit.

### 9.3 Release published

* If the release is wrong but the tag is otherwise valid, edit the release notes or mark it as a
  pre-release; publish a follow-up patch (`v1.0.1`) with the fix.
* If the tag itself points at the wrong commit or contains secrets, treat it as a security incident:
  delete the release, revoke/rotate the exposed credentials, and publish a new patch with a clear
  note. Do not silently move the tag.
* Never force-push `main` or a shared tag as part of a release rollback.

---

## 10. Post-release checks

* Confirm the tag commit is the reviewed commit and the release is not a draft.
* Confirm `install.sh`, the three desktop tarballs, the web bundle and the APK checksums verify.
* Confirm the README/release badge and `docs/ROADMAP.md` reflect the release that actually shipped.
* Open a fresh `## [Unreleased]` section in `CHANGELOG.md` for the next cycle.
* File follow-ups for every caveat (missing firmware asset, unsigned APK, field-QA gap, external
  review finding, mirroring sign-off) explicitly in the release notes/issue tracker.
* Do not claim field readiness, a signed Android release or a completed external security review
  unless the §2 gates are actually closed.

---

## 11. Manual surfaces and known gaps

`scripts/check_versions.py --json` lists the surfaces the checker cannot cover. In summary:

* Android `versionCode` is not derivable from semver; it is checked as a positive integer and
  incremented by `release.py` on a version change, but the owner must confirm monotonicity and the
  Play/F-Droid policy.
* Test counts are not re-run or independently verified; README and ROADMAP must agree, and
  `release.py` changes them only with explicit flags.
* ROADMAP shipped-row content, Today-paragraph prose and the mermaid milestone state are release
  content, not version strings.
* Status/version prose in `docs/hardware/boards.md`, `firmware/README.md`,
  `apps/android/README.md`, `docs/design/pages-catalog.md`, `docs/guides/pages.md` and ADR history is
  owner-edited and deliberately historical.
* `apps/web/src-tauri` has no checked-in `Cargo.lock`; its `Cargo.toml` and `tauri.conf.json` are
  checked.
* The README "Install a release" code comment (`openmesh-bridge --version      # expect vX.Y.Z`) is
  not a script surface; update it by hand with the bump (found at the v1.1.1 cut).
* The SVG current-release pill has a fixed width; very long versions may need a layout tweak.
* The checker performs no network, registry, signature or hardware checks.

Tooling tests are stdlib-only and run without a Rust toolchain, git writes or network:

```bash
python3 -m unittest discover scripts/tests
```

They cover a clean fixture, a mismatched surface, a residual previous-release mention, dry-run
no-write behaviour, `--write` across a temporary copy, second-run idempotency, CHANGELOG renaming,
unknown flags and dirty-tree refusal.
