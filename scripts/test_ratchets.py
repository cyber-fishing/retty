#!/usr/bin/env python3
"""Unit tests for `scripts/coverage-ratchet.py` and `scripts/file-lines-ratchet.py`."""

from __future__ import annotations

import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout


SCRIPTS_DIR = Path(__file__).resolve().parent


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    import sys

    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


cov_ratchet = load_module("coverage_ratchet", SCRIPTS_DIR / "coverage-ratchet.py")
lines_ratchet = load_module("file_lines_ratchet", SCRIPTS_DIR / "file-lines-ratchet.py")


def make_llvm_report(root: Path, files: list[tuple[str, int, int, int, int, list]]) -> dict:
    return {
        "type": "llvm.coverage.json.export",
        "data": [
            {
                "files": [
                    {
                        "filename": str(root / rel),
                        "summary": {
                            "lines": {"covered": lc, "count": lt},
                            "regions": {"covered": rc, "count": rt},
                        },
                        "segments": segs,
                    }
                    for rel, lc, lt, rc, rt, segs in files
                ]
            }
        ],
    }


class CoverageRatchetTests(unittest.TestCase):
    def test_directory_aggregation_and_new_zero_cov_file_interception(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "core/src").mkdir(parents=True)
            (root / "core/src/lib.rs").write_text("//! Module barrel\npub mod a;\n", encoding="utf-8")
            (root / "core/src/a.rs").write_text("fn a() {}\n", encoding="utf-8")
            (root / "core/src/new_untested.rs").write_text("fn b() {}\n", encoding="utf-8")

            baseline = {
                "protected_dirs": ["core/src/"],
                "ignore_files": [],
                "directories": {"core/src/": {"line_pct": 80.0, "region_pct": 75.0}},
                "files": {},
            }
            report = make_llvm_report(
                root,
                [("core/src/a.rs", 90, 100, 85, 100, [[10, 1, 0, True, True, False]])],
            )
            cov = cov_ratchet.parse_llvm_cov(report, root)
            failures, _ = cov_ratchet.check_ratchet(cov, baseline, root=root)
            self.assertEqual(len(failures), 1)
            self.assertIn("core/src/new_untested.rs", failures[0])
            self.assertIn("[COVERAGE-RATCHET FAIL]", failures[0])
            self.assertIn("修复指引", failures[0])

    def test_zero_executed_lines_in_protected_dir_is_blocked(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "core/src").mkdir(parents=True)
            (root / "core/src/a.rs").write_text("fn a() {}\n", encoding="utf-8")
            (root / "core/src/b.rs").write_text("fn b() {}\n", encoding="utf-8")

            baseline = {
                "protected_dirs": ["core/src/"],
                "ignore_files": [],
                "directories": {"core/src/": {"line_pct": 80.0}},
                "files": {},
            }
            report = make_llvm_report(
                root,
                [
                    ("core/src/a.rs", 95, 100, 95, 100, []),
                    ("core/src/b.rs", 0, 5, 0, 5, [[1, 1, 0, True, True, False]]),
                ],
            )
            cov = cov_ratchet.parse_llvm_cov(report, root)
            failures, _ = cov_ratchet.check_ratchet(cov, baseline, root=root)
            self.assertTrue(any("core/src/b.rs" in f and "0.0%" in f for f in failures))

    def test_corrupt_baseline_json_returns_three_part_error_without_traceback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            report_path = root / "cov.json"
            baseline_path = root / "baseline.json"
            report_path.write_text(json.dumps(make_llvm_report(root, [])), encoding="utf-8")
            baseline_path.write_text("{ malformed json", encoding="utf-8")

            stderr = io.StringIO()
            with redirect_stderr(stderr):
                code = cov_ratchet.main(
                    ["--report", str(report_path), "--baseline", str(baseline_path), "--root", str(root)]
                )
            self.assertEqual(code, 1)
            out = stderr.getvalue()
            self.assertIn("[COVERAGE-RATCHET FAIL]", out)
            self.assertIn("修复指引", out)
            self.assertNotIn("Traceback", out)

    def test_monotonic_update_refuses_decrease_and_raises_on_improvement(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "core/src").mkdir(parents=True)
            (root / "core/src/a.rs").write_text("fn a() {}\n", encoding="utf-8")
            baseline_path = root / "baseline.json"
            baseline_path.write_text(
                json.dumps(
                    {
                        "protected_dirs": ["core/src/"],
                        "ignore_files": [],
                        "directories": {"core/src/": {"line_pct": 85.0}},
                        "files": {"core/src/a.rs": {"line_pct": 85.0}},
                    }
                ),
                encoding="utf-8",
            )
            low_report = root / "low.json"
            low_report.write_text(
                json.dumps(make_llvm_report(root, [("core/src/a.rs", 80, 100, 80, 100, [])])),
                encoding="utf-8",
            )
            stderr = io.StringIO()
            with redirect_stderr(stderr):
                code = cov_ratchet.main(
                    ["--report", str(low_report), "--baseline", str(baseline_path), "--root", str(root), "--update"]
                )
            self.assertEqual(code, 1)
            self.assertIn("拒绝静默下调", stderr.getvalue())

            high_report = root / "high.json"
            high_report.write_text(
                json.dumps(make_llvm_report(root, [("core/src/a.rs", 92, 100, 90, 100, [])])),
                encoding="utf-8",
            )
            stdout = io.StringIO()
            with redirect_stdout(stdout):
                code = cov_ratchet.main(
                    ["--report", str(high_report), "--baseline", str(baseline_path), "--root", str(root), "--update"]
                )
            self.assertEqual(code, 0)
            updated = json.loads(baseline_path.read_text(encoding="utf-8"))
            self.assertEqual(updated["files"]["core/src/a.rs"]["line_pct"], 92.0)


class FileLinesRatchetTests(unittest.TestCase):
    def test_detects_growth_and_allows_shrinking(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "src/big.rs"
            target.parent.mkdir(parents=True)
            target.write_text("a\nb\nc\nd\n", encoding="utf-8")

            failures, improvements = lines_ratchet.check_lines(root, {"src/big.rs": 3})
            self.assertEqual(len(failures), 1)
            self.assertIn("[FILE-LINES-RATCHET FAIL]", failures[0])
            self.assertIn("修复指引", failures[0])
            self.assertEqual(improvements, [])

            failures2, improvements2 = lines_ratchet.check_lines(root, {"src/big.rs": 5})
            self.assertEqual(failures2, [])
            self.assertEqual(len(improvements2), 1)


if __name__ == "__main__":
    unittest.main()
