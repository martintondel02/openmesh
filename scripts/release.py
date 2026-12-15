#!/usr/bin/env python3
"""Dry-run-first release version bump for OpenMesh.

The script is deliberately boring and safe:

* **dry-run by default** — it prints a complete unified diff and never writes;
* ``--write`` applies the plan, then refreshes ``Cargo.lock`` with
  ``cargo metadata --format-version 1 --offline`` (the only subprocess it runs besides a
  read-only ``git status``);
* it **never** runs a git write command, and never tags, pushes or publishes;
* it refuses a dirty tree unless ``--allow-dirty`` is passed;
* it refuses unknown flags (argparse, ``allow_abbrev=False``);
* test counts are changed only from explicit, measured flags; release-note
  content (shipped rows, mermaid state, banner "next" milestone) is never
  invented and is reported as a manual-review warning;
* a second run with the same target/date is a no-op.

Version surfaces are the ones the manual v0.8.0/v0.9.0 cuts touched: workspace
Cargo.toml + internal dependency pins, Cargo.lock, web/Tauri, Android Gradle,
firmware, llms.txt, README (banner/today/status/APK), ROADMAP (status/date/
Today/counts), OpenAPI info, SVG badge/description/lane, the web shell and the
demo bridge version. CHANGELOG ``## [Unreleased]`` can be renamed with
``--changelog-section``.

Usage:
    python3 scripts/release.py --version 1.0.0 --date 2026-12-16
    python3 scripts/release.py --version 1.0.0 --date 2026-12-16 --write
    python3 scripts/release.py --version 1.0.0 --changelog-section \
        --rust-tests 566 --web-tests 555 --android-tests 223 \
        --firmware-cases 71 --firmware-assertions 4275 --write
"""

from __future__ import annotations

import argparse
import datetime as _dt
import difflib
import re
import shutil
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SEMVER_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
COUNT_KEYS = (
    "rust_tests",
    "web_tests",
    "android_tests",
    "firmware_cases",
    "firmware_assertions",
)


class ReleaseError(RuntimeError):
    """A safe, user-actionable failure."""


@dataclass
class Edit:
    path: str
    before: str
    after: str
    notes: list[str] = field(default_factory=list)


@dataclass
class Plan:
    root: Path
    current: str
    target: str
    date: str
    edits: list[Edit] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)
    lock_needed: bool = False
    lock_stale: list[str] = field(default_factory=list)
    lock_before: str = ""
    lock_after: str = ""


def parse_semver(value: str) -> tuple[int, int, int]:
    match = SEMVER_RE.fullmatch(value or "")
    if not match:
        raise ReleaseError(f"version must be X.Y.Z (got {value!r})")
    return tuple(int(part) for part in match.groups())


def _date_arg(value: str) -> str:
    try:
        parsed = _dt.date.fromisoformat(value)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"date must be YYYY-MM-DD (got {value!r})") from exc
    return parsed.isoformat()


def _count_arg(value: str) -> int:
    cleaned = value.replace(",", "").replace("_", "")
    if not cleaned.isdigit():
        raise argparse.ArgumentTypeError(f"count must be a non-negative integer (got {value!r})")
    return int(cleaned)


def _positive_int(value: str) -> int:
    parsed = _count_arg(value)
    if parsed < 1:
        raise argparse.ArgumentTypeError("versionCode must be >= 1")
    return parsed


def _read(root: Path, rel: str) -> str:
    path = root / rel
    if not path.is_file():
        raise ReleaseError(f"missing required release surface: {rel}")
    return path.read_text(encoding="utf-8")


def _workspace_version(root: Path) -> str:
    data = tomllib.loads(_read(root, "Cargo.toml"))
    version = data.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(version, str):
        raise ReleaseError("Cargo.toml has no [workspace.package] version")
    parse_semver(version)
    return version


def _workspace_members(root: Path) -> list[str]:
    data = tomllib.loads(_read(root, "Cargo.toml"))
    members = data.get("workspace", {}).get("members")
    if not isinstance(members, list) or not members:
        raise ReleaseError("Cargo.toml has no [workspace] members")
    names: list[str] = []
    for member in members:
        if not isinstance(member, str):
            raise ReleaseError(f"invalid workspace member {member!r}")
        package = tomllib.loads(_read(root, f"{member}/Cargo.toml")).get("package", {})
        name = package.get("name")
        if not isinstance(name, str):
            raise ReleaseError(f"{member}/Cargo.toml has no [package] name")
        names.append(name)
    return names


def _lock_versions(root: Path) -> dict[str, str]:
    try:
        data = tomllib.loads(_read(root, "Cargo.lock"))
    except (ReleaseError, tomllib.TOMLDecodeError):
        return {}
    versions: dict[str, str] = {}
    for package in data.get("package", []):
        if isinstance(package, dict) and isinstance(package.get("name"), str):
            versions[package["name"]] = str(package.get("version"))
    return versions


def _lock_mismatches(root: Path, target: str) -> list[str]:
    versions = _lock_versions(root)
    stale: list[str] = []
    for name in _workspace_members(root):
        if versions.get(name) != target:
            stale.append(name)
    return stale


def _sub_group(
    text: str,
    pattern: re.Pattern[str],
    target: str,
    label: str,
    notes: list[str],
    allow_multiple: bool = False,
) -> str:
    """Replace group 1...3 by keeping prefix/suffix groups and inserting target."""

    def repl(match: re.Match[str]) -> str:
        # Two-group patterns keep only prefix+suffix; three-group patterns
        # capture the old version in group 2 and the suffix in group 3.
        suffix = match.group(3) if (match.lastindex or 0) >= 3 else match.group(2)
        return match.group(1) + target + suffix

    new, count = pattern.subn(repl, text, count=0 if allow_multiple else 1)
    if count and new != text:
        notes.append(label)
    return new


def _update_readme(
    text: str,
    target: str,
    counts: dict[str, int | None],
    notes: list[str],
    warnings: list[str],
) -> str:
    text = _sub_group(
        text,
        re.compile(r"(shipped through \*\*v)([0-9]+\.[0-9]+\.[0-9]+)(\*\*)"),
        target,
        "README roadmap banner",
        notes,
    )
    text = _sub_group(
        text,
        re.compile(r"(\*\*What you get today \(v)([0-9]+\.[0-9]+\.[0-9]+)(\):\*\*)"),
        target,
        "README What-you-get heading",
        notes,
    )
    text = _sub_group(
        text,
        re.compile(r"(?m)^(## Feature status \(v)([0-9]+\.[0-9]+\.[0-9]+)(\))$"),
        target,
        "README feature-status heading",
        notes,
    )
    text = _sub_group(
        text,
        re.compile(r"(adb install openmesh-v)([0-9]+\.[0-9]+\.[0-9]+)(-android-debug\.apk)"),
        target,
        "README APK filename",
        notes,
    )

    readme_counts = re.compile(
        r"(?s)(\*\*Verified at this tag:\*\* )(\d+)( Rust tests · )(\d+)( web tests · )"
        r"(\d+)( Android JVM test methods · )(\d+)( firmware host\s+cases \()([\d,]+)"
        r"( assertions\))"
    )
    match = readme_counts.search(text)
    if not match and any(value is not None for value in counts.values()):
        warnings.append(
            "README test-count line was not recognized; measured counts were not applied"
        )
    if match:
        values = [
            counts["rust_tests"],
            counts["web_tests"],
            counts["android_tests"],
            counts["firmware_cases"],
            counts["firmware_assertions"],
        ]
        if any(value is not None for value in values):
            current = [
                int(match.group(2)),
                int(match.group(4)),
                int(match.group(6)),
                int(match.group(8)),
                int(match.group(10).replace(",", "")),
            ]
            new_values = [value if value is not None else current[i] for i, value in enumerate(values)]
            replacement = (
                f"{match.group(1)}{new_values[0]}{match.group(3)}{new_values[1]}"
                f"{match.group(5)}{new_values[2]}{match.group(7)}{new_values[3]}"
                f"{match.group(9)}{new_values[4]:,}{match.group(11)}"
            )
            if replacement != match.group(0):
                text = text[: match.start()] + replacement + text[match.end() :]
                notes.append("README measured test counts")
    return text


def _update_roadmap(
    text: str,
    target: str,
    date: str,
    counts: dict[str, int | None],
    notes: list[str],
    warnings: list[str],
) -> str:
    text = _sub_group(
        text,
        re.compile(r"(current release \*\*v)([0-9]+\.[0-9]+\.[0-9]+)(\*\*)"),
        target,
        "ROADMAP current-release status",
        notes,
    )
    text, date_count = re.subn(
        r"(last updated \*\*)\d{4}-\d{2}-\d{2}(\*\*)",
        lambda match: match.group(1) + date + match.group(2),
        text,
        count=1,
    )
    if date_count and f"last updated **{date}**" in text:
        notes.append("ROADMAP last-updated date")
    text = _sub_group(
        text,
        re.compile(r"(\*\*Today:\*\* v)([0-9]+\.[0-9]+\.[0-9]+)( is the current tagged release)"),
        target,
        "ROADMAP Today version",
        notes,
    )

    roadmap_counts = re.compile(
        r"(?s)(The tree carries \*\*)([\d,]+)(\s+Rust tests\*\*, \*\*)([\d,]+)"
        r"( web tests\*\*, \*\*)([\d,]+)( Android JVM test methods\*\* and \*\*)([\d,]+)"
        r"( firmware host cases\s+\()([\d,]+)( assertions\)\*\*)"
    )
    match = roadmap_counts.search(text)
    if not match and any(value is not None for value in counts.values()):
        warnings.append(
            "ROADMAP test-count sentence was not recognized; measured counts were not applied"
        )
    if match:
        values = [
            counts["rust_tests"],
            counts["web_tests"],
            counts["android_tests"],
            counts["firmware_cases"],
            counts["firmware_assertions"],
        ]
        if any(value is not None for value in values):
            current = [
                int(match.group(2).replace(",", "")),
                int(match.group(4).replace(",", "")),
                int(match.group(6).replace(",", "")),
                int(match.group(8).replace(",", "")),
                int(match.group(10).replace(",", "")),
            ]
            new_values = [value if value is not None else current[i] for i, value in enumerate(values)]
            replacement = (
                f"{match.group(1)}{new_values[0]}{match.group(3)}{new_values[1]}"
                f"{match.group(5)}{new_values[2]}{match.group(7)}{new_values[3]}"
                f"{match.group(9)}{new_values[4]:,}{match.group(11)}"
            )
            if replacement != match.group(0):
                text = text[: match.start()] + replacement + text[match.end() :]
                notes.append("ROADMAP measured test counts")
    return text


def _update_changelog(
    text: str,
    target: str,
    date: str,
    enable: bool,
    notes: list[str],
    warnings: list[str],
) -> tuple[str, str | None]:
    release_re = re.compile(rf"(?m)^## \[{re.escape(target)}\] - (\d{{4}}-\d{{2}}-\d{{2}})[ \t]*$")
    existing = release_re.search(text)
    if existing:
        if existing.group(1) != date:
            warnings.append(
                f"CHANGELOG already has ## [{target}] - {existing.group(1)}; "
                f"left the date unchanged (requested {date})"
            )
        return text, None
    if not enable:
        warnings.append(
            f"CHANGELOG has no ## [{target}] heading; finalize it and pass --changelog-section"
        )
        return text, None
    unreleased = re.compile(r"(?m)^## \[Unreleased\][ \t]*$")
    match = unreleased.search(text)
    if not match:
        return (
            text,
            "CHANGELOG has no ## [Unreleased] section and no "
            f"## [{target}] - {date} heading. Add ## [Unreleased] with the release entries "
            "(or add the dated heading manually), then re-run.",
        )
    text = text[: match.start()] + f"## [{target}] - {date}" + text[match.end() :]
    notes.append(f"CHANGELOG [Unreleased] -> [{target}] - {date}")
    warnings.append(
        "CHANGELOG now uses the target release heading; add a fresh ## [Unreleased] "
        "section before the next release cycle"
    )
    return text, None


def _update_android(
    text: str,
    target: str,
    current: str,
    requested_code: int | None,
    notes: list[str],
    warnings: list[str],
) -> tuple[str, str | None]:
    text = _sub_group(
        text,
        re.compile(r'(?m)^(\s*versionName\s*=\s*")[^"]+(")'),
        target,
        "Android versionName",
        notes,
    )
    if target == current:
        if requested_code is not None:
            warnings.append(
                "--android-version-code ignored because the version did not change"
            )
        return text, None
    code_match = re.search(r"(?m)^(\s*versionCode\s*=\s*)(\d+)\s*$", text)
    if not code_match:
        return text, "Android build.gradle.kts has no versionCode; add an integer"
    old_code = int(code_match.group(2))
    new_code = requested_code if requested_code is not None else old_code + 1
    if new_code <= old_code:
        return (
            text,
            f"--android-version-code {new_code} must be greater than the current {old_code}",
        )
    text = (
        text[: code_match.start()]
        + code_match.group(1)
        + str(new_code)
        + text[code_match.end() :]
    )
    notes.append(f"Android versionCode {old_code} -> {new_code}")
    return text, None


def _update_svg(text: str, current: str, target: str, notes: list[str], warnings: list[str]) -> str:
    if current == target:
        return text
    old = f"v{current}"
    count = text.count(old)
    if not count:
        warnings.append(f"docs/assets/roadmap.svg has no {old} occurrence; review the badge manually")
        return text
    text = text.replace(old, f"v{target}")
    notes.append(f"SVG current-release text ({count} occurrence(s))")
    return text


def _replace_file(
    root: Path,
    rel: str,
    updater,
    edits: list[Edit],
) -> str:
    before = _read(root, rel)
    notes: list[str] = []
    after = updater(before, notes)
    if after != before:
        edits.append(Edit(rel, before, after, notes))
    return after


def build_plan(
    root: Path,
    target: str,
    date: str,
    changelog_section: bool,
    counts: dict[str, int | None],
    android_code: int | None,
) -> Plan:
    current = _workspace_version(root)
    parse_semver(target)
    if parse_semver(target) < parse_semver(current):
        raise ReleaseError(f"target v{target} is lower than the current workspace version v{current}")
    plan = Plan(root=root, current=current, target=target, date=date)

    # Cargo.toml: workspace version + internal dependency pins.
    def cargo_updater(text: str, notes: list[str]) -> str:
        text = _sub_group(
            text,
            re.compile(r'(?m)(^\[workspace\.package\][\s\S]*?^version\s*=\s*")[^"]+(")'),
            target,
            "Cargo.toml workspace version",
            notes,
        )
        text = _sub_group(
            text,
            re.compile(
                r'(?m)^(openmesh-[a-z0-9-]+\s*=\s*\{[^}\n]*?version\s*=\s*")[^"]+(")'
            ),
            target,
            "Cargo.toml internal dependency pins",
            notes,
            allow_multiple=True,
        )
        return text

    _replace_file(root, "Cargo.toml", cargo_updater, plan.edits)

    # Web/Tauri, firmware, docs and clients.
    _replace_file(
        root,
        "apps/web/package.json",
        lambda text, notes: _sub_group(
            text,
            re.compile(r'(?m)^(  "version": ")[^"]+(")'),
            target,
            "apps/web/package.json version",
            notes,
        ),
        plan.edits,
    )
    _replace_file(
        root,
        "apps/web/src-tauri/Cargo.toml",
        lambda text, notes: _sub_group(
            text,
            re.compile(r'(?m)^(version = ")[^"]+(")'),
            target,
            "Tauri Cargo.toml version",
            notes,
        ),
        plan.edits,
    )
    _replace_file(
        root,
        "apps/web/src-tauri/tauri.conf.json",
        lambda text, notes: _sub_group(
            text,
            re.compile(r'(?m)^(  "version": ")[^"]+(")'),
            target,
            "Tauri tauri.conf.json version",
            notes,
        ),
        plan.edits,
    )
    android_path = "apps/android/app/build.gradle.kts"
    android_before = _read(root, android_path)
    android_notes: list[str] = []
    android_after, android_error = _update_android(
        android_before, target, current, android_code, android_notes, plan.warnings
    )
    if android_error:
        plan.errors.append(android_error)
    elif android_after != android_before:
        plan.edits.append(Edit(android_path, android_before, android_after, android_notes))
    _replace_file(
        root,
        "firmware/lib/openmesh/library.json",
        lambda text, notes: _sub_group(
            text,
            re.compile(r'(?m)^(  "version": ")[^"]+(")'),
            target,
            "firmware library.json version",
            notes,
        ),
        plan.edits,
    )
    _replace_file(
        root,
        "firmware/platformio.ini",
        lambda text, notes: _sub_group(
            text,
            re.compile(r'(-DOM_FW_VERSION=\\")([^"\\]+)(\\")'),
            target,
            "firmware platformio.ini OM_FW_VERSION",
            notes,
        ),
        plan.edits,
    )
    _replace_file(
        root,
        "llms.txt",
        lambda text, notes: _sub_group(
            text,
            re.compile(r"(?m)^(OpenMesh v)([0-9]+\.[0-9]+\.[0-9]+)(\.)"),
            target,
            "llms.txt OpenMesh version",
            notes,
        ),
        plan.edits,
    )
    _replace_file(
        root,
        "README.md",
        lambda text, notes: _update_readme(text, target, counts, notes, plan.warnings),
        plan.edits,
    )
    _replace_file(
        root,
        "docs/ROADMAP.md",
        lambda text, notes: _update_roadmap(text, target, date, counts, notes, plan.warnings),
        plan.edits,
    )
    _replace_file(
        root,
        "docs/api/openapi.json",
        lambda text, notes: _openapi_updater(text, target, notes),
        plan.edits,
    )
    _replace_file(
        root,
        "docs/assets/roadmap.svg",
        lambda text, notes: _update_svg(text, current, target, notes, plan.warnings),
        plan.edits,
    )
    _replace_file(
        root,
        "apps/web/src/components/layout/Shell.tsx",
        lambda text, notes: _sub_group(
            text,
            re.compile(r"(OpenMesh v)([0-9]+\.[0-9]+\.[0-9]+)()"),
            target,
            "web shell version",
            notes,
        ),
        plan.edits,
    )
    _replace_file(
        root,
        "apps/web/src/lib/mock/data.ts",
        lambda text, notes: _sub_group(
            text,
            re.compile(r"(bridge_version: ')([0-9]+\.[0-9]+\.[0-9]+)(-demo')"),
            target,
            "demo bridge_version",
            notes,
        ),
        plan.edits,
    )

    # CHANGELOG rename (optional, explicit).
    changelog_before = _read(root, "CHANGELOG.md")
    changelog_notes: list[str] = []
    changelog_after, changelog_error = _update_changelog(
        changelog_before,
        target,
        date,
        changelog_section,
        changelog_notes,
        plan.warnings,
    )
    if changelog_error:
        plan.errors.append(changelog_error)
    elif changelog_after != changelog_before:
        plan.edits.append(Edit("CHANGELOG.md", changelog_before, changelog_after, changelog_notes))

    # Manual-review warnings for release-note content.
    roadmap_text = _read(root, "docs/ROADMAP.md")
    if not re.search(rf"(?m)^\| \[v{re.escape(target)}\]\(", roadmap_text):
        plan.warnings.append(
            f"ROADMAP section 2 has no shipped row for v{target}; add it with the real "
            "headline/highlights (this script does not fabricate release notes)"
        )
    plan.warnings.append(
        "Review ROADMAP's Today paragraph, the shipped-release row and the mermaid milestone "
        "state; the script only updates the version/date/count fields, not release-note content"
    )
    plan.warnings.append(
        "Review README's roadmap banner 'next' milestone and What-you-get bullets; the script "
        "only updates version strings and measured counts"
    )
    if target != current:
        plan.warnings.append(
            "Review docs/hardware/boards.md, firmware/README.md, apps/android/README.md and "
            "docs/design/ pages for status prose that intentionally tracks the current release"
        )
        plan.warnings.append(
            "Review the SVG lane headline/date range and the OpenAPI info.summary wording; the "
            "script updates only version text and date/count fields"
        )

    supplied = [key for key in COUNT_KEYS if counts.get(key) is not None]
    missing = [key for key in COUNT_KEYS if counts.get(key) is None]
    if not supplied:
        plan.warnings.append(
            "README/ROADMAP test counts were left unchanged; pass measured values with "
            "--rust-tests/--web-tests/--android-tests/--firmware-cases/--firmware-assertions "
            "(never guess)"
        )
    elif missing:
        plan.warnings.append(
            "test counts left unchanged for: "
            + ", ".join(key.replace("_", " ") for key in missing)
            + "; pass measured values for every surface or confirm the existing numbers"
        )

    # Cargo.lock refresh is required when a workspace member version is stale.
    try:
        plan.lock_stale = _lock_mismatches(root, target)
    except ReleaseError as exc:
        plan.warnings.append(f"cannot pre-check Cargo.lock: {exc}")
        plan.lock_stale = ["<unknown>"]
    plan.lock_needed = bool(plan.lock_stale)

    if target == current and not plan.edits and not plan.lock_needed:
        plan.warnings.append("nothing to change; the tree is already at the requested version")
    return plan


def _openapi_updater(text: str, target: str, notes: list[str]) -> str:
    text = _sub_group(
        text,
        re.compile(r'(?m)^(    "version": ")[^"]+(")'),
        target,
        "OpenAPI info.version",
        notes,
    )
    text = _sub_group(
        text,
        re.compile(
            r'("summary": "Local REST control API for an OpenMesh bridge \(v)'
            r'[0-9]+\.[0-9]+\.[0-9]+(,)'
        ),
        target,
        "OpenAPI info.summary version",
        notes,
    )
    return text


def _git_status(root: Path) -> tuple[list[str] | None, str | None]:
    git = shutil.which("git")
    if not git:
        return None, "git is not installed"
    try:
        proc = subprocess.run(
            [git, "-C", str(root), "status", "--porcelain"],
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return None, str(exc)
    if proc.returncode != 0:
        return None, (proc.stderr or proc.stdout or "git status failed").strip()
    return [line for line in proc.stdout.splitlines() if line.strip()], None


def _refresh_cargo_lock(root: Path) -> str:
    cargo = shutil.which("cargo")
    if not cargo:
        raise ReleaseError(
            "cargo was not found; Cargo.lock cannot be refreshed. Install Rust or run "
            "`cargo metadata --format-version 1` manually after the bump."
        )
    try:
        proc = subprocess.run(
            [cargo, "metadata", "--format-version", "1", "--offline"],
            cwd=root,
            capture_output=True,
            text=True,
            timeout=300,
            check=False,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise ReleaseError(f"cargo metadata could not be started: {exc}") from exc
    if proc.returncode != 0:
        tail = (proc.stderr or proc.stdout or "").strip().splitlines()[-8:]
        detail = "\n  ".join(tail) if tail else "(no output)"
        raise ReleaseError(
            "cargo metadata --offline failed while refreshing Cargo.lock:\n  "
            + detail
            + "\nCargo.toml/Cargo.lock were rolled back. Run "
            "`cargo metadata --format-version 1` once (with registry access if "
            "needed) and re-run this script."
        )
    return proc.stderr


def _apply(root: Path, plan: Plan) -> str:
    """Apply the plan. Returns the lockfile stderr/notes text for the summary."""
    cargo_before = _read(root, "Cargo.toml") if (root / "Cargo.toml").is_file() else ""
    lock_path = root / "Cargo.lock"
    lock_existed = lock_path.is_file()
    lock_before = lock_path.read_text(encoding="utf-8") if lock_existed else ""

    cargo_edit = next((edit for edit in plan.edits if edit.path == "Cargo.toml"), None)
    if cargo_edit:
        (root / "Cargo.toml").write_text(cargo_edit.after, encoding="utf-8")

    if plan.lock_needed:
        try:
            stderr = _refresh_cargo_lock(root)
        except ReleaseError:
            (root / "Cargo.toml").write_text(cargo_before, encoding="utf-8")
            if lock_existed:
                lock_path.write_text(lock_before, encoding="utf-8")
            elif lock_path.exists():
                lock_path.unlink()
            raise
        remaining = _lock_mismatches(root, plan.target)
        if remaining:
            (root / "Cargo.toml").write_text(cargo_before, encoding="utf-8")
            if lock_existed:
                lock_path.write_text(lock_before, encoding="utf-8")
            elif lock_path.exists():
                lock_path.unlink()
            raise ReleaseError(
                "cargo metadata succeeded but Cargo.lock still has stale workspace members: "
                + ", ".join(remaining)
                + ". Cargo.toml/Cargo.lock were rolled back."
            )
    else:
        stderr = ""

    plan.lock_before = lock_before
    plan.lock_after = lock_path.read_text(encoding="utf-8") if lock_path.is_file() else ""

    for edit in plan.edits:
        if edit.path == "Cargo.toml":
            continue
        (root / edit.path).write_text(edit.after, encoding="utf-8")
    return stderr


def _diff(path: str, before: str, after: str, notes: list[str]) -> str:
    header = f"--- {path}"
    if notes:
        header += f" ({'; '.join(notes)})"
    lines = list(
        difflib.unified_diff(
            before.splitlines(keepends=True),
            after.splitlines(keepends=True),
            fromfile=f"a/{path}",
            tofile=f"b/{path}",
            n=2,
        )
    )
    return header + "\n" + "".join(lines)


def _diff_stats(path: str, before: str, after: str) -> tuple[int, int]:
    added = removed = 0
    for line in difflib.unified_diff(
        before.splitlines(keepends=True),
        after.splitlines(keepends=True),
        fromfile=f"a/{path}",
        tofile=f"b/{path}",
        n=0,
    ):
        if line.startswith("+++") or line.startswith("---"):
            continue
        if line.startswith("+"):
            added += 1
        elif line.startswith("-"):
            removed += 1
    return added, removed


def _print_plan(plan: Plan, write: bool, lock_note: str = "") -> None:
    mode = "APPLY" if write else "DRY RUN"
    print(f"{mode}: v{plan.current} -> v{plan.target} ({plan.date})")
    if not write:
        print("No files will be written. Re-run with --write to apply.")
    print()
    for warning in plan.warnings:
        print(f"warning: {warning}")
    if plan.warnings:
        print()

    if not plan.edits and not plan.lock_needed:
        print("No changes: every managed surface already matches the requested release.")
        print("Second run is a no-op (idempotent).")
        return

    added_total = removed_total = 0
    for edit in plan.edits:
        print(_diff(edit.path, edit.before, edit.after, edit.notes))
        added, removed = _diff_stats(edit.path, edit.before, edit.after)
        added_total += added
        removed_total += removed
        print()

    if plan.lock_needed:
        if write:
            if plan.lock_before != plan.lock_after:
                print(
                    _diff(
                        "Cargo.lock",
                        plan.lock_before,
                        plan.lock_after,
                        ["workspace member versions"],
                    )
                )
                lock_added, lock_removed = _diff_stats(
                    "Cargo.lock", plan.lock_before, plan.lock_after
                )
                added_total += lock_added
                removed_total += lock_removed
                print()
            if lock_note.strip():
                print(f"Cargo.lock refreshed by cargo metadata (stderr: {lock_note.strip()})")
            else:
                print("Cargo.lock refreshed by cargo metadata --format-version 1 --offline")
        else:
            print(
                "Cargo.lock: would be refreshed by "
                "`cargo metadata --format-version 1 --offline` on --write"
            )
        print()

    print(
        f"{len(plan.edits)} file(s) changed, {added_total} insertion(s), "
        f"{removed_total} deletion(s)"
        + (", plus Cargo.lock refresh" if plan.lock_needed else "")
    )
    print()
    print("Human-only git commands (this script never runs them):")
    print("  git status --short")
    print("  git diff --check")
    print("  git diff")
    print("  git add -A   # only after confirming the tree contains release changes only")
    print(f'  git commit -m "release: v{plan.target}"')
    print(f'  git tag -a v{plan.target} -m "OpenMesh v{plan.target}"')
    print("  git push origin main")
    print(f"  git push origin v{plan.target}")
    print()
    print("Then watch the Release workflow and verify the assets (docs/operations/release.md).")


def main(argv: list[str] | None = None) -> int:
    default_date = _dt.datetime.now(_dt.timezone.utc).date().isoformat()
    parser = argparse.ArgumentParser(
        description="Dry-run-first OpenMesh release version bump (never runs git write commands).",
        allow_abbrev=False,
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=ROOT,
        help="repository root (default: the checkout containing this script)",
    )
    parser.add_argument(
        "--version",
        dest="target_version",
        metavar="X.Y.Z",
        help="target release version (default: current workspace version)",
    )
    parser.add_argument(
        "--date",
        type=_date_arg,
        default=default_date,
        metavar="YYYY-MM-DD",
        help=f"release date for CHANGELOG/ROADMAP (default: {default_date})",
    )
    parser.add_argument(
        "--write",
        action="store_true",
        help="apply the plan (default is a read-only dry run)",
    )
    parser.add_argument(
        "--allow-dirty",
        action="store_true",
        help="proceed even if git status is not clean",
    )
    parser.add_argument(
        "--changelog-section",
        action="store_true",
        help="rename ## [Unreleased] to ## [X.Y.Z] - date (fails with guidance if absent)",
    )
    parser.add_argument("--rust-tests", type=_count_arg, metavar="N", help="measured Rust test count")
    parser.add_argument("--web-tests", type=_count_arg, metavar="N", help="measured web test count")
    parser.add_argument(
        "--android-tests", type=_count_arg, metavar="N", help="measured Android JVM test count"
    )
    parser.add_argument(
        "--firmware-cases", type=_count_arg, metavar="N", help="measured firmware host-test cases"
    )
    parser.add_argument(
        "--firmware-assertions",
        type=_count_arg,
        metavar="N",
        help="measured firmware host-test assertions",
    )
    parser.add_argument(
        "--android-version-code",
        type=_positive_int,
        metavar="N",
        help="explicit Android versionCode (default: increment by 1 on a version change)",
    )
    args = parser.parse_args(argv)

    root = args.root.resolve()
    try:
        current = _workspace_version(root)
        target = args.target_version or current
        parse_semver(target)
        if parse_semver(target) < parse_semver(current):
            raise ReleaseError(
                f"target v{target} is lower than the current workspace version v{current}"
            )
        if args.target_version is None:
            print(f"no --version given; checking/repairing current v{current}")

        dirty, dirty_error = _git_status(root)
        if dirty is None:
            if not args.allow_dirty:
                raise ReleaseError(
                    "cannot verify a clean tree ("
                    + (dirty_error or "not a git checkout")
                    + "); pass --allow-dirty to override"
                )
            print(f"warning: clean-tree check unavailable ({dirty_error}); continuing", file=sys.stderr)
        elif dirty:
            listing = "\n  ".join(dirty[:20])
            if not args.allow_dirty:
                raise ReleaseError(
                    "the working tree is dirty; commit or stash the changes, or pass "
                    "--allow-dirty after reviewing them:\n  " + listing
                )
            print(
                f"warning: working tree is dirty ({len(dirty)} path(s)); continuing because "
                "--allow-dirty was passed",
                file=sys.stderr,
            )

        counts = {
            "rust_tests": args.rust_tests,
            "web_tests": args.web_tests,
            "android_tests": args.android_tests,
            "firmware_cases": args.firmware_cases,
            "firmware_assertions": args.firmware_assertions,
        }
        plan = build_plan(
            root,
            target,
            args.date,
            args.changelog_section,
            counts,
            args.android_version_code,
        )
        if plan.errors:
            for error in plan.errors:
                print(f"release: error: {error}", file=sys.stderr)
            return 1
        if args.write:
            lock_note = _apply(root, plan)
            _print_plan(plan, write=True, lock_note=lock_note)
        else:
            _print_plan(plan, write=False)
    except ReleaseError as exc:
        print(f"release: error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
