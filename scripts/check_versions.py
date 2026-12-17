#!/usr/bin/env python3
"""Verify every current-release version surface against the workspace version.

The intended version is the single source of truth in ``Cargo.toml`` under
``[workspace.package] version``.  This checker is read-only and stdlib-only:

* every current-version surface must carry that version (and therefore must not
  still say the previous released version);
* ``Cargo.lock`` must contain the same version for every workspace member;
* the OpenAPI ``info.version`` and summary must match;
* README and ROADMAP test counts must agree with each other (the checker does
  not invent or re-run test counts);
* historical references (CHANGELOG headings, ROADMAP shipped rows/milestones,
  ADR/hardware/guide history) are either outside the current-surface patterns
  or explicitly allowlisted by path+line pattern below.

Usage:
    python3 scripts/check_versions.py [--root PATH] [--json]

Exit status is non-zero on mismatch and the fix hint names the file and the
expected value.  CI runs it in the docs job; ``scripts/check.sh`` runs it after
the docs/content checkers.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SEMVER_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
VERSION_TOKEN_RE = re.compile(r"\bv?(\d+\.\d+\.\d+)\b")
CHANGELOG_HEADING_RE = re.compile(r"(?m)^## \[(\d+\.\d+\.\d+)\]")

# Explicit allowlist for historical references inside the files that otherwise
# carry current-release strings.  These are path+line patterns, never a whole
# file: the status/Today/badge lines in the same files are checked exactly.
ALLOWLIST: list[tuple[str, re.Pattern[str], str]] = [
    (
        "README.md",
        re.compile(r"^\| \*\*.*\*\*.*✅ v\d+\.\d+\.\d+;"),
        "feature-status table records the release that shipped each area",
    ),
    (
        "docs/ROADMAP.md",
        re.compile(r"^\| \[v\d+\.\d+\.\d+\]\(https://github\.com/[^)]+/releases/tag/v"),
        "shipped-release history row",
    ),
    (
        "docs/ROADMAP.md",
        re.compile(r"shipped in v\d+\.\d+\.\d+"),
        "milestone history",
    ),
    (
        "docs/ROADMAP.md",
        re.compile(r"v\d+\.\d+\.\d+ ships"),
        "historical release caveat",
    ),
    (
        "docs/ROADMAP.md",
        re.compile(r"on top of the v\d+\.\d+\.\d+"),
        "historical narrative",
    ),
    (
        "README.md",
        re.compile(r"^\*\*New in v\d+\.\d+\.\d+:\*\*"),
        "release highlights history (the previous release's 'New in' paragraph)",
    ),
    (
        "README.md",
        re.compile(r"^> \*\*Update from v\d+\.\d+\.\d+:\*\*"),
        "upgrade note naming the release whose images carried the defect",
    ),
    (
        "README.md",
        re.compile(r"^\| \*\*(OpenWeb pages|Android)\*\* \| .*\bin v\d+\.\d+\.\d+:"),
        "feature-status row records the release that shipped each area",
    ),
    (
        "docs/assets/roadmap.svg",
        re.compile(r'<text x="(?!1410")\d+" y="210"[^>]*>v\d+\.\d+\.\d+</text>'),
        "historical milestone lane label (the latest lane at x=1410 is checked exactly)",
    ),
    (
        "docs/api/openapi.json",
        re.compile(r'^\s*"description":'),
        "OpenAPI description keeps the contract history of earlier releases",
    ),
]

# Current-release files scanned for stale mentions of the immediately previous
# release.  CHANGELOG and ADR/guide files are deliberately not scanned: they are
# historical documents by contract.
STALE_SCAN_FILES = [
    "README.md",
    "llms.txt",
    "docs/ROADMAP.md",
    "docs/assets/roadmap.svg",
    "docs/api/openapi.json",
    "apps/web/src/components/layout/Shell.tsx",
    "apps/web/src/lib/mock/data.ts",
]

UNCOVERED = [
    "Android versionCode is not derivable from semver; only a positive integer is checked. "
    "release.py increments it on --write or accepts --android-version-code.",
    "README/ROADMAP test counts are not independently verified (no CI data source); the checker "
    "only checks that both files exist and agree. release.py changes them only with explicit "
    "--rust-tests/--web-tests/--android-tests/--firmware-cases/--firmware-assertions values.",
    "ROADMAP shipped-row content and the mermaid milestone state are release-note content, not "
    "version strings; the owner must add/update them (release.py only warns).",
    "docs/hardware/boards.md, firmware/README.md, apps/android/README.md, docs/design/pages-catalog.md, "
    "docs/guides/pages.md and ADR history may carry status/version prose; they are historical or "
    "owner-edited documents and are not treated as current-version surfaces.",
    "apps/web/src-tauri has no checked-in Cargo.lock; tauri.conf.json and the Tauri Cargo.toml are "
    "both checked.",
    "The SVG badge pill width is fixed; very long version strings may need a manual layout tweak.",
    "No network/registry or git-state checks are performed by the checker.",
]


class CheckError(RuntimeError):
    """Fatal problem that prevents the checker from deriving a version."""


@dataclass
class Finding:
    path: str
    line: int | None
    message: str
    expected: str | None = None
    found: str | None = None
    hint: str = ""

    def as_dict(self) -> dict[str, object]:
        return {
            "path": self.path,
            "line": self.line,
            "message": self.message,
            "expected": self.expected,
            "found": self.found,
            "hint": self.hint,
        }


@dataclass
class Report:
    version: str
    previous: str | None
    checked: int = 0
    failures: list[Finding] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    allowlisted: list[dict[str, object]] = field(default_factory=list)

    @property
    def ok(self) -> bool:
        return not self.failures

    def as_dict(self) -> dict[str, object]:
        return {
            "ok": self.ok,
            "version": self.version,
            "previous_release": self.previous,
            "checked": self.checked,
            "failures": [f.as_dict() for f in self.failures],
            "warnings": self.warnings,
            "allowlisted_historical": self.allowlisted,
            "uncovered_surfaces": UNCOVERED,
        }


def _line(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def _read(root: Path, rel: str) -> str:
    path = root / rel
    if not path.is_file():
        raise CheckError(f"missing required surface: {rel}")
    return path.read_text(encoding="utf-8")


def _load_toml(root: Path, rel: str) -> dict:
    try:
        return tomllib.loads(_read(root, rel))
    except tomllib.TOMLDecodeError as exc:
        raise CheckError(f"{rel}: invalid TOML: {exc}") from exc


def _load_json(root: Path, rel: str) -> dict:
    try:
        return json.loads(_read(root, rel))
    except json.JSONDecodeError as exc:
        raise CheckError(f"{rel}: invalid JSON: {exc}") from exc


def _workspace_version(root: Path) -> str:
    data = _load_toml(root, "Cargo.toml")
    version = data.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(version, str):
        raise CheckError(
            "Cargo.toml has no [workspace.package] version; that line is the "
            "single source of truth for the release version"
        )
    if not SEMVER_RE.fullmatch(version):
        raise CheckError(f"Cargo.toml workspace version {version!r} is not X.Y.Z")
    return version


def _workspace_members(root: Path) -> list[str]:
    data = _load_toml(root, "Cargo.toml")
    members = data.get("workspace", {}).get("members")
    if not isinstance(members, list) or not members:
        raise CheckError("Cargo.toml has no [workspace] members list")
    names: list[str] = []
    for member in members:
        if not isinstance(member, str):
            raise CheckError(f"Cargo.toml workspace member {member!r} is not a path")
        package = _load_toml(root, f"{member}/Cargo.toml").get("package", {})
        name = package.get("name")
        if not isinstance(name, str):
            raise CheckError(f"{member}/Cargo.toml has no [package] name")
        names.append(name)
    return names


def _check_regex(
    report: Report,
    root: Path,
    rel: str,
    label: str,
    pattern: re.Pattern[str],
    hint: str,
) -> set[int]:
    """Check every match of pattern group 1 against the workspace version."""
    try:
        text = _read(root, rel)
    except CheckError as exc:
        report.failures.append(Finding(rel, None, str(exc), hint=hint))
        return set()
    matches = list(pattern.finditer(text))
    report.checked += 1
    if not matches:
        report.failures.append(
            Finding(
                rel,
                None,
                f"{label}: expected pattern not found",
                expected=report.version,
                hint=hint,
            )
        )
        return set()
    failed: set[int] = set()
    for match in matches:
        found = match.group(1)
        if found != report.version:
            line = _line(text, match.start())
            failed.add(line)
            report.failures.append(
                Finding(
                    rel,
                    line,
                    f"{label}: current version is stale",
                    expected=report.version,
                    found=found,
                    hint=hint,
                )
            )
    return failed


def _check_cargo_manifest(report: Report, root: Path) -> set[int]:
    """Check workspace.package version and internal dependency version pins."""
    text = _read(root, "Cargo.toml")
    data = _load_toml(root, "Cargo.toml")
    failed: set[int] = set()

    version = data.get("workspace", {}).get("package", {}).get("version")
    report.checked += 1
    if version != report.version:
        match = re.search(r"(?m)^version\s*=\s*\"([^\"]+)\"", text)
        line = _line(text, match.start()) if match else None
        if line:
            failed.add(line)
        report.failures.append(
            Finding(
                "Cargo.toml",
                line,
                "workspace.package version differs from its own source of truth",
                expected=report.version,
                found=str(version),
                hint="fix [workspace.package] version in Cargo.toml",
            )
        )

    dependencies = data.get("workspace", {}).get("dependencies", {})
    for name, spec in dependencies.items():
        if not str(name).startswith("openmesh-"):
            continue
        report.checked += 1
        name_pos = text.find(str(name))
        line = _line(text, name_pos) if name_pos >= 0 else None
        if not isinstance(spec, dict) or "path" not in spec:
            continue
        found = spec.get("version")
        if not isinstance(found, str):
            report.failures.append(
                Finding(
                    "Cargo.toml",
                    line,
                    f"internal dependency {name} has no version pin",
                    expected=report.version,
                    found=None,
                    hint=f'add version = "{report.version}" to {name} in [workspace.dependencies]',
                )
            )
            if line:
                failed.add(line)
            continue
        if found != report.version:
            report.failures.append(
                Finding(
                    "Cargo.toml",
                    line,
                    f"internal dependency {name} has a stale version",
                    expected=report.version,
                    found=found,
                    hint=f'update {name} version in [workspace.dependencies]',
                )
            )
            if line:
                failed.add(line)
    return failed


def _check_cargo_lock(report: Report, root: Path) -> set[int]:
    """Check that every workspace member in Cargo.lock carries the version."""
    try:
        data = _load_toml(root, "Cargo.lock")
        members = _workspace_members(root)
    except CheckError as exc:
        report.failures.append(Finding("Cargo.lock", None, str(exc), hint="run cargo metadata"))
        return set()
    packages = data.get("package", [])
    by_name = {p.get("name"): p for p in packages if isinstance(p, dict)}
    lock_text = _read(root, "Cargo.lock")
    failed: set[int] = set()
    for name in members:
        report.checked += 1
        entry = by_name.get(name)
        match = re.search(
            rf'(?m)^\[\[package\]\]\nname = "{re.escape(name)}"\nversion = "([^"]+)"',
            lock_text,
        )
        line = _line(lock_text, match.start()) if match else None
        if entry is None:
            report.failures.append(
                Finding(
                    "Cargo.lock",
                    line,
                    f"workspace member {name} is missing from Cargo.lock",
                    expected=report.version,
                    hint="run cargo metadata --format-version 1 (Cargo.lock is refreshed by release.py --write)",
                )
            )
            continue
        found = entry.get("version")
        if found != report.version:
            report.failures.append(
                Finding(
                    "Cargo.lock",
                    line,
                    f"workspace member {name} has a stale lock version",
                    expected=report.version,
                    found=str(found),
                    hint="run cargo metadata --format-version 1 (Cargo.lock is refreshed by release.py --write)",
                )
            )
            if line:
                failed.add(line)
    return failed


def _check_json_field(
    report: Report,
    root: Path,
    rel: str,
    label: str,
    key: str,
    hint: str,
) -> set[int]:
    try:
        data = _load_json(root, rel)
    except CheckError as exc:
        report.failures.append(Finding(rel, None, str(exc), hint=hint))
        return set()
    report.checked += 1
    found = data.get(key)
    if found != report.version:
        report.failures.append(
            Finding(rel, None, f"{label} is stale", expected=report.version, found=str(found), hint=hint)
        )
    return set()


def _check_openapi(report: Report, root: Path) -> set[int]:
    rel = "docs/api/openapi.json"
    try:
        data = _load_json(root, rel)
        text = _read(root, rel)
    except CheckError as exc:
        report.failures.append(Finding(rel, None, str(exc), hint="fix the OpenAPI document"))
        return set()
    failed: set[int] = set()
    info = data.get("info", {})
    report.checked += 1
    version = info.get("version")
    version_match = re.search(r'(?m)^    "version": "([^"]+)"', text)
    version_line = _line(text, version_match.start()) if version_match else None
    if version != report.version:
        report.failures.append(
            Finding(
                rel,
                version_line,
                "OpenAPI info.version is stale",
                expected=report.version,
                found=str(version),
                hint="update info.version (release.py does this on --write)",
            )
        )
        if version_line:
            failed.add(version_line)

    report.checked += 1
    summary = info.get("summary")
    summary_ok = isinstance(summary, str) and re.search(
        rf"\(v{re.escape(report.version)},", summary
    )
    if not summary_ok:
        summary_match = re.search(r'(?m)^    "summary": "([^"]+)"', text)
        summary_line = _line(text, summary_match.start()) if summary_match else None
        found = None
        if isinstance(summary, str):
            inner = re.search(r"\(v([0-9]+\.[0-9]+\.[0-9]+),", summary)
            found = inner.group(1) if inner else summary
        report.failures.append(
            Finding(
                rel,
                summary_line,
                "OpenAPI info.summary does not name the current version",
                expected=report.version,
                found=found,
                hint="update the (vX.Y.Z, …) prefix in info.summary",
            )
        )
        if summary_line:
            failed.add(summary_line)
    return failed


def _check_test_counts(report: Report, root: Path) -> set[int]:
    readme_text = _read(root, "README.md")
    roadmap_text = _read(root, "docs/ROADMAP.md")
    readme_re = re.compile(
        r"(?s)\*\*Verified at this tag:\*\* (\d+)(?: Rust tests · )(\d+)(?: web tests · )"
        r"(\d+)(?: Android JVM test methods · )(\d+)(?: firmware host\s+cases \()([\d,]+)"
        r"(?: assertions\))"
    )
    roadmap_re = re.compile(
        r"(?s)The tree carries \*\*([\d,]+)\s+Rust tests\*\*, \*\*([\d,]+) web tests\*\*, "
        r"\*\*([\d,]+) Android JVM test methods\*\* and \*\*([\d,]+) firmware host cases\s+"
        r"\(([\d,]+) assertions\)\*\*"
    )
    report.checked += 2
    readme = readme_re.search(readme_text)
    roadmap = roadmap_re.search(roadmap_text)
    if not readme:
        report.failures.append(
            Finding(
                "README.md",
                None,
                "Verified-at-this-tag test-count line not found",
                hint="restore the measured counts line (never invent numbers)",
            )
        )
    if not roadmap:
        report.failures.append(
            Finding(
                "docs/ROADMAP.md",
                None,
                "Today test-count sentence not found",
                hint="restore the measured counts sentence (never invent numbers)",
            )
        )
    failed: set[int] = set()
    if readme and roadmap:
        readme_counts = [int(v.replace(",", "")) for v in readme.groups()]
        roadmap_counts = [int(v.replace(",", "")) for v in roadmap.groups()]
        if readme_counts != roadmap_counts:
            report.failures.append(
                Finding(
                    "README.md",
                    None,
                    "README and ROADMAP test counts disagree",
                    expected="README counts == ROADMAP counts",
                    found=f"README {readme_counts} vs ROADMAP {roadmap_counts}",
                    hint="update both from the same measured CI/dev run; pass the numbers to release.py",
                )
            )
        report.warnings.append(
            "test counts are not independently verified by this checker; both files agree on "
            f"Rust={readme_counts[0]}, web={readme_counts[1]}, Android={readme_counts[2]}, "
            f"firmware={readme_counts[3]} cases/{readme_counts[4]} assertions"
        )
    return failed


def _check_android_version_code(report: Report, root: Path) -> set[int]:
    rel = "apps/android/app/build.gradle.kts"
    text = _read(root, rel)
    report.checked += 1
    match = re.search(r"(?m)^\s*versionCode\s*=\s*(\d+)\s*$", text)
    if not match:
        report.failures.append(
            Finding(rel, None, "versionCode is missing", hint="set an increasing versionCode")
        )
        return set()
    if int(match.group(1)) < 1:
        report.failures.append(
            Finding(
                rel,
                _line(text, match.start()),
                "versionCode is not a positive integer",
                hint="Android requires versionCode >= 1 (release.py increments it)",
            )
        )
        return {_line(text, match.start())}
    report.warnings.append(
        f"Android versionCode {match.group(1)} is not derived from semver; verify it increased"
    )
    return set()


def _check_roadmap_mermaid(report: Report, root: Path) -> set[int]:
    text = _read(root, "docs/ROADMAP.md")
    report.checked += 1
    block = re.search(r"```mermaid\s+(.*?)```", text, re.S)
    short = ".".join(report.version.split(".")[:2])
    if not block:
        report.failures.append(
            Finding(
                "docs/ROADMAP.md",
                None,
                "dependency-sketch mermaid block not found",
                expected=f"v{short}",
                hint="restore the mermaid dependency sketch",
            )
        )
        return set()
    match = re.search(rf"\bv{re.escape(short)}\b", block.group(1))
    if not match:
        line = _line(text, block.start())
        report.failures.append(
            Finding(
                "docs/ROADMAP.md",
                line,
                "mermaid dependency sketch does not mention the current milestone",
                expected=f"v{short}",
                hint="update the mermaid milestone node (owner-reviewed release content)",
            )
        )
        return {line}
    return set()


def _check_changelog(report: Report, root: Path) -> set[int]:
    text = _read(root, "CHANGELOG.md")
    report.checked += 1
    if not re.search(rf"(?m)^## \[{re.escape(report.version)}\] - \d{{4}}-\d{{2}}-\d{{2}}\s*$", text):
        report.failures.append(
            Finding(
                "CHANGELOG.md",
                None,
                f"no dated release heading for {report.version}",
                expected=f"## [{report.version}] - YYYY-MM-DD",
                hint="finalize the entries, then run release.py --changelog-section "
                "(or add the heading manually)",
            )
        )
    if re.search(r"(?m)^## \[Unreleased\]\s*$", text):
        report.warnings.append(
            "CHANGELOG still has an [Unreleased] section; finalize it before tagging"
        )
    return set()


def _check_release_doc(report: Report, root: Path) -> set[int]:
    report.checked += 1
    if not (root / "docs/operations/release.md").is_file():
        report.failures.append(
            Finding(
                "docs/operations/release.md",
                None,
                "release runbook is missing",
                hint="restore the release runbook linked from CONTRIBUTING.md",
            )
        )
    return set()


def _stale_scan(report: Report, root: Path, failed_lines: set[tuple[str, int]]) -> None:
    """Flag residual mentions of the immediately previous release."""
    try:
        changelog = _read(root, "CHANGELOG.md")
    except CheckError:
        return
    released = CHANGELOG_HEADING_RE.findall(changelog)
    candidates = [v for v in released if v != report.version]
    if not candidates:
        return
    previous = max(candidates, key=lambda v: tuple(int(p) for p in v.split(".")))
    report.previous = previous
    seen: set[tuple[str, int, str]] = set()
    for rel in STALE_SCAN_FILES:
        try:
            text = _read(root, rel)
        except CheckError:
            continue
        for lineno, line in enumerate(text.splitlines(), start=1):
            if (rel, lineno) in failed_lines:
                continue
            for match in VERSION_TOKEN_RE.finditer(line):
                found = match.group(1)
                if found != previous:
                    continue
                key = (rel, lineno, found)
                if key in seen:
                    continue
                seen.add(key)
                allowed = next(
                    (
                        reason
                        for path, pattern, reason in ALLOWLIST
                        if path == rel and pattern.search(line)
                    ),
                    None,
                )
                if allowed:
                    report.allowlisted.append(
                        {
                            "path": rel,
                            "line": lineno,
                            "version": found,
                            "reason": allowed,
                            "text": line.strip()[:200],
                        }
                    )
                else:
                    report.failures.append(
                        Finding(
                            rel,
                            lineno,
                            f"current-release file still mentions previous release v{previous}",
                            expected=report.version,
                            found=found,
                            hint="update the current-version surface, or add a documented "
                            "path+pattern allowlist entry in scripts/check_versions.py",
                        )
                    )


def check(root: Path) -> Report:
    version = _workspace_version(root)
    report = Report(version=version, previous=None)
    failed_lines: set[tuple[str, int]] = set()

    failed_lines.update(("Cargo.toml", n) for n in _check_cargo_manifest(report, root))
    failed_lines.update(("Cargo.lock", n) for n in _check_cargo_lock(report, root))

    manifest_checks = [
        ("apps/web/package.json", "package.json version"),
        ("apps/web/src-tauri/Cargo.toml", "Tauri package version"),
        ("apps/web/src-tauri/tauri.conf.json", "Tauri app version"),
        ("firmware/lib/openmesh/library.json", "firmware library version"),
    ]
    for rel, label in manifest_checks:
        if rel.endswith(".json"):
            failed_lines.update((rel, n) for n in _check_json_field(report, root, rel, label, "version", f"set {label} to the workspace version"))
        else:
            data = _load_toml(root, rel)
            found = data.get("package", {}).get("version")
            report.checked += 1
            if found != report.version:
                text = _read(root, rel)
                match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
                line = _line(text, match.start()) if match else None
                report.failures.append(
                    Finding(
                        rel,
                        line,
                        f"{label} is stale",
                        expected=report.version,
                        found=str(found),
                        hint=f"set {label} to the workspace version",
                    )
                )
                if line:
                    failed_lines.add((rel, line))

    pattern_checks = [
        (
            "apps/android/app/build.gradle.kts",
            "Android versionName",
            re.compile(r'(?m)^\s*versionName\s*=\s*"([^"]+)"'),
            "set versionName to the workspace version (release.py does this on --write)",
        ),
        (
            "firmware/platformio.ini",
            "firmware OM_FW_VERSION",
            re.compile(r'-DOM_FW_VERSION=\\"([^"\\]+)\\"'),
            "set -DOM_FW_VERSION to the workspace version",
        ),
        (
            "llms.txt",
            "llms.txt OpenMesh version",
            re.compile(r"(?m)^OpenMesh v([0-9]+\.[0-9]+\.[0-9]+)\."),
            "update the OpenMesh vX.Y.Z line in llms.txt",
        ),
        (
            "README.md",
            "README roadmap banner",
            re.compile(r"shipped through \*\*v([0-9]+\.[0-9]+\.[0-9]+)\*\*"),
            "update the shipped-through version in the README banner",
        ),
        (
            "README.md",
            "README What you get today",
            re.compile(r"\*\*What you get today \(v([0-9]+\.[0-9]+\.[0-9]+)\):\*\*"),
            "update the What-you-get-today heading",
        ),
        (
            "README.md",
            "README Feature status heading",
            re.compile(r"(?m)^## Feature status \(v([0-9]+\.[0-9]+\.[0-9]+)\)$"),
            "update the Feature-status heading",
        ),
        (
            "README.md",
            "README release APK filename",
            re.compile(r"adb install openmesh-v([0-9]+\.[0-9]+\.[0-9]+)-android-debug\.apk"),
            "update the APK filename in the Android install snippet",
        ),
        (
            "docs/ROADMAP.md",
            "ROADMAP status line",
            re.compile(r"current release \*\*v([0-9]+\.[0-9]+\.[0-9]+)\*\*"),
            "update the current-release status line",
        ),
        (
            "docs/ROADMAP.md",
            "ROADMAP Today paragraph",
            re.compile(r"\*\*Today:\*\* v([0-9]+\.[0-9]+\.[0-9]+) is the current tagged release"),
            "update the Today paragraph's version (and re-check its content)",
        ),
        (
            "docs/assets/roadmap.svg",
            "SVG current-release description",
            re.compile(r"Shipped releases v[0-9.]+ to v([0-9]+\.[0-9]+\.[0-9]+),"),
            "update the SVG description's shipped-through version",
        ),
        (
            "docs/assets/roadmap.svg",
            "SVG current-release badge",
            re.compile(r'<text x="1472" y="100"[^>]*>v([0-9]+\.[0-9]+\.[0-9]+)</text>'),
            "update the current-release badge text in docs/assets/roadmap.svg",
        ),
        (
            "docs/assets/roadmap.svg",
            "SVG latest-release lane label",
            re.compile(r'<text x="1410" y="210"[^>]*>v([0-9]+\.[0-9]+\.[0-9]+)</text>'),
            "update the latest-release lane label in docs/assets/roadmap.svg",
        ),
        (
            "apps/web/src/components/layout/Shell.tsx",
            "web shell version",
            re.compile(r"OpenMesh v([0-9]+\.[0-9]+\.[0-9]+)"),
            "update the footer version in Shell.tsx",
        ),
        (
            "apps/web/src/lib/mock/data.ts",
            "demo bridge version",
            re.compile(r"bridge_version: '([0-9]+\.[0-9]+\.[0-9]+)-demo'"),
            "update the demo bridge_version in mock/data.ts",
        ),
    ]
    for rel, label, pattern, hint in pattern_checks:
        failed_lines.update((rel, n) for n in _check_regex(report, root, rel, label, pattern, hint))

    failed_lines.update(("docs/api/openapi.json", n) for n in _check_openapi(report, root))
    failed_lines.update(("README.md", n) for n in _check_test_counts(report, root))
    failed_lines.update(
        ("apps/android/app/build.gradle.kts", n) for n in _check_android_version_code(report, root)
    )
    failed_lines.update(("docs/ROADMAP.md", n) for n in _check_roadmap_mermaid(report, root))
    failed_lines.update(("CHANGELOG.md", n) for n in _check_changelog(report, root))
    failed_lines.update(("docs/operations/release.md", n) for n in _check_release_doc(report, root))

    _stale_scan(report, root, failed_lines)
    return report


def _print_human(report: Report) -> None:
    if report.failures:
        print(
            f"versions: {len(report.failures)} mismatch(es) against v{report.version}",
            file=sys.stderr,
        )
        for failure in report.failures:
            location = failure.path + (f":{failure.line}" if failure.line else "")
            detail = failure.message
            if failure.found is not None:
                detail += f" (found {failure.found!r})"
            print(f"  {location}: {detail}", file=sys.stderr)
            if failure.expected is not None:
                print(f"    expected: {failure.expected}", file=sys.stderr)
            if failure.hint:
                print(f"    fix: {failure.hint}", file=sys.stderr)
        print(
            "\nThe workspace version is the single source of truth; run "
            "scripts/release.py --write --version X.Y.Z to bump, then re-run this check.",
            file=sys.stderr,
        )
        return
    print(f"versions OK: {report.checked} current-version surfaces match v{report.version}")
    if report.allowlisted:
        print(f"  {len(report.allowlisted)} allowlisted historical reference(s) (use --json for detail)")
    for warning in report.warnings:
        print(f"  warning: {warning}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify all current-release version surfaces against Cargo.toml.",
        allow_abbrev=False,
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=ROOT,
        help="repository root (default: the checkout containing this script)",
    )
    parser.add_argument("--json", action="store_true", help="emit a machine-readable summary")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    try:
        report = check(root)
    except CheckError as exc:
        if args.json:
            print(
                json.dumps(
                    {"ok": False, "error": str(exc), "uncovered_surfaces": UNCOVERED},
                    indent=2,
                    sort_keys=True,
                )
            )
        else:
            print(f"versions: error: {exc}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(report.as_dict(), indent=2, sort_keys=True))
    else:
        _print_human(report)
    return 0 if report.ok else 1


if __name__ == "__main__":
    sys.exit(main())
