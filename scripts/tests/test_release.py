"""Tests for scripts/release.py (stdlib unittest only; fake git/cargo on PATH)."""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from fixture_repo import RELEASE, build_repo, fake_tools, run_script, snapshot  # noqa: E402


class ReleaseTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "repo"
        build_repo(self.root)
        self.bin = Path(self.tmp.name) / "bin"
        self.marker = Path(self.tmp.name) / "cargo-called"

    def release(self, *args: str, env=None):
        return run_script(RELEASE, self.root, *args, env=env)

    def tools(self, *, git_status: str = "", cargo_exit: int = 0):
        env = fake_tools(self.bin, git_status=git_status, cargo_exit=cargo_exit)[1]
        env["FAKE_CARGO_MARKER"] = str(self.marker)
        return env

    def write_bump(self, *extra: str, env=None):
        args = [
            "--version",
            "1.0.0",
            "--date",
            "2026-12-16",
            "--changelog-section",
            "--write",
            *extra,
        ]
        return self.release(*args, env=env)

    def test_dry_run_produces_no_writes(self) -> None:
        env = self.tools()
        before = snapshot(self.root)
        proc = self.release(
            "--version",
            "1.0.0",
            "--date",
            "2026-12-16",
            "--changelog-section",
            env=env,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("DRY RUN", proc.stdout)
        self.assertIn("No files will be written", proc.stdout)
        self.assertIn("Cargo.lock: would be refreshed", proc.stdout)
        self.assertIn("git tag -a v1.0.0", proc.stdout)
        self.assertFalse(self.marker.exists(), "dry run must not invoke cargo metadata")
        self.assertEqual(snapshot(self.root), before)

    def test_write_updates_all_surfaces(self) -> None:
        env = self.tools()
        proc = self.write_bump(
            "--rust-tests",
            "600",
            "--web-tests",
            "580",
            "--android-tests",
            "274",
            "--firmware-cases",
            "75",
            "--firmware-assertions",
            "4463",
            env=env,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertTrue(self.marker.exists(), "--write must invoke cargo metadata")

        cargo = tomllib.loads((self.root / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(cargo["workspace"]["package"]["version"], "1.0.0")
        for spec in cargo["workspace"]["dependencies"].values():
            self.assertEqual(spec["version"], "1.0.0")

        lock = tomllib.loads((self.root / "Cargo.lock").read_text(encoding="utf-8"))
        self.assertEqual(
            {package["name"]: package["version"] for package in lock["package"]},
            {
                "openmesh-core": "1.0.0",
                "openmesh-image": "1.0.0",
                "openmesh-voice": "1.0.0",
            },
        )

        self.assertEqual(
            json.loads((self.root / "apps/web/package.json").read_text())["version"], "1.0.0"
        )
        tauri = tomllib.loads((self.root / "apps/web/src-tauri/Cargo.toml").read_text())
        self.assertEqual(tauri["package"]["version"], "1.0.0")
        self.assertEqual(
            json.loads((self.root / "apps/web/src-tauri/tauri.conf.json").read_text())["version"],
            "1.0.0",
        )
        self.assertEqual(
            json.loads((self.root / "firmware/lib/openmesh/library.json").read_text())["version"],
            "1.0.0",
        )
        platformio = (self.root / "firmware/platformio.ini").read_text()
        self.assertIn('-DOM_FW_VERSION=\\"1.0.0\\"', platformio)
        gradle = (self.root / "apps/android/app/build.gradle.kts").read_text()
        self.assertIn('versionName = "1.0.0"', gradle)
        self.assertIn("versionCode = 13", gradle)

        readme = (self.root / "README.md").read_text()
        self.assertIn("shipped through **v1.0.0**", readme)
        self.assertIn("What you get today (v1.0.0)", readme)
        self.assertIn("## Feature status (v1.0.0)", readme)
        self.assertIn("openmesh-v1.0.0-android-debug.apk", readme)
        self.assertIn("600 Rust tests", readme)
        self.assertIn("4,463 assertions", readme)

        roadmap = (self.root / "docs/ROADMAP.md").read_text()
        self.assertIn("current release **v1.0.0**", roadmap)
        self.assertIn("last updated **2026-12-16**", roadmap)
        self.assertIn("**Today:** v1.0.0 is the current tagged release", roadmap)
        self.assertIn("600", roadmap)
        self.assertIn("4,463 assertions", roadmap)

        openapi = json.loads((self.root / "docs/api/openapi.json").read_text())
        self.assertEqual(openapi["info"]["version"], "1.0.0")
        self.assertIn("(v1.0.0,", openapi["info"]["summary"])

        svg = (self.root / "docs/assets/roadmap.svg").read_text()
        self.assertEqual(svg.count("v1.0.0"), 3)
        self.assertNotIn("v0.9.0", svg)
        self.assertIn("OpenMesh v1.0.0", (self.root / "apps/web/src/components/layout/Shell.tsx").read_text())
        self.assertIn(
            "bridge_version: '1.0.0-demo'",
            (self.root / "apps/web/src/lib/mock/data.ts").read_text(),
        )
        self.assertIn("OpenMesh v1.0.0", (self.root / "llms.txt").read_text())

        changelog = (self.root / "CHANGELOG.md").read_text()
        self.assertIn("## [1.0.0] - 2026-12-16", changelog)
        self.assertNotIn("## [Unreleased]", changelog)
        self.assertIn("### Added", changelog)

    def test_second_write_is_idempotent(self) -> None:
        env = self.tools()
        first = self.write_bump(env=env)
        self.assertEqual(first.returncode, 0, first.stderr + first.stdout)
        after_first = snapshot(self.root)
        self.marker.unlink()
        second = self.write_bump(env=env)
        self.assertEqual(second.returncode, 0, second.stderr + second.stdout)
        self.assertIn("No changes", second.stdout)
        self.assertFalse(self.marker.exists(), "a no-op run must not invoke cargo metadata")
        self.assertEqual(snapshot(self.root), after_first)

    def test_unknown_flag_is_refused(self) -> None:
        before = snapshot(self.root)
        proc = self.release("--not-a-real-flag")
        self.assertEqual(proc.returncode, 2)
        self.assertIn("unrecognized arguments", proc.stderr)
        self.assertEqual(snapshot(self.root), before)

    def test_dirty_tree_is_refused(self) -> None:
        env = self.tools(git_status=" M README.md")
        before = snapshot(self.root)
        proc = self.release("--version", "1.0.0", env=env)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("dirty", proc.stderr)
        self.assertEqual(snapshot(self.root), before)

        allowed = self.release("--version", "1.0.0", "--allow-dirty", env=env)
        self.assertEqual(allowed.returncode, 0, allowed.stderr + allowed.stdout)
        self.assertIn("--allow-dirty", allowed.stderr)
        self.assertEqual(snapshot(self.root), before)

    def test_changelog_section_requires_unreleased(self) -> None:
        changelog = self.root / "CHANGELOG.md"
        text = changelog.read_text()
        text = text.replace("## [Unreleased]\n\n", "")
        text = text.replace("## [0.9.0] - 2026-12-15\n\n", "")
        changelog.write_text(text)
        before = snapshot(self.root)
        env = self.tools()
        proc = self.release(
            "--version", "1.0.0", "--date", "2026-12-16", "--changelog-section", env=env
        )
        self.assertEqual(proc.returncode, 1)
        self.assertIn("## [Unreleased]", proc.stderr)
        self.assertIn("Add", proc.stderr)
        self.assertEqual(snapshot(self.root), before)

    def test_android_version_code_can_be_explicit(self) -> None:
        env = self.tools()
        proc = self.write_bump("--android-version-code", "42", env=env)
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("versionCode = 42", (self.root / "apps/android/app/build.gradle.kts").read_text())

    def test_android_version_code_must_increase(self) -> None:
        env = self.tools()
        before = snapshot(self.root)
        proc = self.write_bump("--android-version-code", "12", env=env)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("must be greater", proc.stderr)
        self.assertEqual(snapshot(self.root), before)
        self.assertIn(
            'versionName = "0.9.0"',
            (self.root / "apps/android/app/build.gradle.kts").read_text(),
        )

    def test_counts_are_not_changed_without_flags(self) -> None:
        env = self.tools()
        proc = self.write_bump(env=env)
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        readme = (self.root / "README.md").read_text()
        self.assertIn("566 Rust tests", readme)
        self.assertIn("cases (4,275 assertions)", readme)
        self.assertIn("left unchanged", proc.stdout)

    def test_lower_target_is_refused(self) -> None:
        before = snapshot(self.root)
        proc = self.release("--version", "0.8.0", "--allow-dirty")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("lower than", proc.stderr)
        self.assertEqual(snapshot(self.root), before)

    @unittest.skipUnless(shutil.which("cargo"), "cargo is not installed")
    def test_write_with_real_cargo_refreshes_lock(self) -> None:
        """The fake cargo proves the call path; this proves the real toolchain output."""
        proc = self.write_bump("--allow-dirty", env=os.environ.copy())
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        lock = tomllib.loads((self.root / "Cargo.lock").read_text(encoding="utf-8"))
        for package in lock["package"]:
            if package["name"].startswith("openmesh-"):
                self.assertEqual(package["version"], "1.0.0")
        self.assertIn("Cargo.lock", proc.stdout)
        self.assertIn('version = "1.0.0"', proc.stdout)

    def test_cargo_failure_rolls_back_manifest_and_lock(self) -> None:
        env = self.tools(cargo_exit=1)
        before = snapshot(self.root)
        proc = self.write_bump(env=env)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("cargo metadata", proc.stderr)
        self.assertIn("rolled back", proc.stderr)
        # A rolled-back write may touch mtimes; content must be byte-identical.
        self.assertEqual(
            {path: digest for path, (digest, _mtime) in snapshot(self.root).items()},
            {path: digest for path, (digest, _mtime) in before.items()},
        )


if __name__ == "__main__":
    unittest.main()
