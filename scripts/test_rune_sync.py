"""Unit tests for scripts/rune_sync.py."""

from __future__ import annotations

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import rune_sync  # noqa: E402

OLD_SHA = "37278d5d507e3bf3a5e5a7ea30ae3025b56423d9"
NEW_SHA = "27bcea61ac3f48b1849bfa29d8a92614f6358a14"

SAMPLE_CARGO = f"""
[workspace.dependencies]
rune-i18n = {{ git = "https://github.com/anomalyco/rune", rev = "{OLD_SHA}", default-features = false }}

[dependencies]
rune-kit-core = {{ default-features = false, features = ["markdown", "mermaid", "math"], git = "https://github.com/anomalyco/rune", rev = "{OLD_SHA}" }}
rune = {{ features = ["tooling", "svg-text"], git = "https://github.com/anomalyco/rune", rev = "{OLD_SHA}" }}
"""


class RuneSyncTests(unittest.TestCase):
    def test_reads_and_bumps_real_workspace_cargo_toml(self) -> None:
        cargo = pathlib.Path(__file__).resolve().parent.parent / "Cargo.toml"
        pinned = rune_sync.read_pinned_rev(cargo.read_text(encoding="utf-8"))
        self.assertRegex(pinned, r"^[0-9a-f]{40}$")

    def test_bump_rewrites_all_three_pins(self) -> None:
        updated, prev = rune_sync.bump_cargo_toml(SAMPLE_CARGO, NEW_SHA)
        self.assertEqual(prev, OLD_SHA)
        self.assertEqual(rune_sync.read_pinned_rev(updated), NEW_SHA)
        self.assertNotIn(OLD_SHA, updated)

    def test_drifted_pins_raise(self) -> None:
        drifted = SAMPLE_CARGO.replace(OLD_SHA, NEW_SHA, 1)
        with self.assertRaises(ValueError):
            rune_sync.read_pinned_rev(drifted)

    def test_invalid_target_sha_raises(self) -> None:
        with self.assertRaises(ValueError):
            rune_sync.bump_cargo_toml(SAMPLE_CARGO, "not-a-sha")

    def test_binary_search_finds_exact_first_bad_commit(self) -> None:
        commits = [
            {"sha": f"{i:040x}", "author": "dev", "subject": f"commit {i}"}
            for i in range(1, 21)
        ]
        bad_index = 14

        def predicate(sha: str) -> tuple[bool, str]:
            idx = int(sha, 16) - 1
            if idx < bad_index:
                return True, ""
            return False, f"overlap at {idx}"

        culprit, steps, tail, exact = rune_sync.binary_search_first_bad(
            commits, predicate, max_steps=8
        )
        self.assertTrue(exact)
        self.assertIsNotNone(culprit)
        self.assertEqual(culprit["sha"], commits[bad_index]["sha"])
        self.assertLessEqual(steps, 6)
        self.assertIn("overlap at", tail)

    def test_render_issue_markdown_includes_marker_culprit_and_logs(self) -> None:
        title, body = rune_sync.render_issue_markdown(
            pinned=OLD_SHA,
            target=NEW_SHA,
            run_url="https://github.com/cyber-fishing/retty/actions/runs/1",
            prepare_result="success",
            linux_result="failure",
            macos_result="success",
            windows_result="success",
            bisect_data={
                "exact": True,
                "steps_tested": 4,
                "range_len": 12,
                "check_cmd": "cargo test --workspace --locked -- --test-threads=1",
                "culprit": {
                    "sha": NEW_SHA,
                    "author": "bot",
                    "subject": "fix(text): wrap width",
                },
                "failure_tail": "cross-tree text overlap",
            },
            failure_logs={"canary-linux": "layout_audit FAILED"},
        )
        self.assertIn(NEW_SHA[:8], title)
        self.assertIn(f"<!-- rune-canary-sha:{NEW_SHA} -->", body)
        self.assertIn("fix(text): wrap width", body)
        self.assertIn("layout_audit FAILED", body)


if __name__ == "__main__":
    unittest.main()
