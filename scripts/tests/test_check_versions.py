"""Tests for scripts/check_versions.py (stdlib unittest only)."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_versions  # noqa: E402
from fixture_repo import CHECKER, RELEASE, build_repo, fake_tools, run_script  # noqa: E402


class CheckerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "repo"
        build_repo(self.root)

    def run_check(self, *args: str):
        return run_script(CHECKER, self.root, *args)

    def bump(self) -> None:
        bin_dir, env = fake_tools(Path(self.tmp.name) / "bin")
        proc = run_script(
            RELEASE,
            self.root,
            "--version",
            "1.0.0",
            "--date",
            "2026-12-16",
            "--changelog-section",
            "--write",
            env=env,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertTrue((bin_dir / "cargo").is_file())

    def test_clean_fixture_passes(self) -> None:
        report = check_versions.check(self.root)
        self.assertTrue(report.ok, [f.as_dict() for f in report.failures])
        self.assertEqual(report.version, "0.9.0")
        self.assertEqual(report.previous, "0.8.0")
        self.assertGreater(report.checked, 30)
        self.assertEqual(len(report.allowlisted), 3)

    def test_mismatched_package_json_fails(self) -> None:
        path = self.root / "apps/web/package.json"
        path.write_text(path.read_text().replace('"0.9.0"', '"0.9.1"'), encoding="utf-8")
        proc = self.run_check("--json")
        self.assertEqual(proc.returncode, 1)
        report = json.loads(proc.stdout)
        self.assertFalse(report["ok"])
        paths = {failure["path"] for failure in report["failures"]}
        self.assertIn("apps/web/package.json", paths)

    def test_openapi_mismatch_fails(self) -> None:
        path = self.root / "docs/api/openapi.json"
        path.write_text(path.read_text().replace('"version": "0.9.0"', '"version": "0.9.1"'), encoding="utf-8")
        proc = self.run_check()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("docs/api/openapi.json", proc.stderr)
        self.assertIn("OpenAPI info.version", proc.stderr)

    def test_counts_disagreement_fails(self) -> None:
        path = self.root / "README.md"
        path.write_text(path.read_text().replace("566 Rust tests", "567 Rust tests"), encoding="utf-8")
        proc = self.run_check()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("README and ROADMAP test counts disagree", proc.stderr)

    def test_bumped_tree_allows_history(self) -> None:
        self.bump()
        proc = self.run_check("--json")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        report = json.loads(proc.stdout)
        self.assertTrue(report["ok"])
        self.assertEqual(report["version"], "1.0.0")
        self.assertEqual(report["previous_release"], "0.9.0")
        allowed = {(item["path"], item["version"]) for item in report["allowlisted_historical"]}
        self.assertIn(("README.md", "0.9.0"), allowed)
        self.assertIn(("docs/ROADMAP.md", "0.9.0"), allowed)

    def test_residual_previous_version_fails(self) -> None:
        self.bump()
        shell = self.root / "apps/web/src/components/layout/Shell.tsx"
        shell.write_text(shell.read_text().replace("OpenMesh v1.0.0", "OpenMesh v0.9.0"), encoding="utf-8")
        proc = self.run_check()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("apps/web/src/components/layout/Shell.tsx", proc.stderr)
        self.assertIn("stale", proc.stderr)

    def test_json_is_deterministic(self) -> None:
        first = self.run_check("--json")
        second = self.run_check("--json")
        self.assertEqual(first.returncode, 0)
        self.assertEqual(first.stdout, second.stdout)

    def test_missing_release_runbook_fails(self) -> None:
        (self.root / "docs/operations/release.md").unlink()
        proc = self.run_check()
        self.assertEqual(proc.returncode, 1)
        self.assertIn("release runbook is missing", proc.stderr)


if __name__ == "__main__":
    unittest.main()
