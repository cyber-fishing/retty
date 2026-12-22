"""Unit tests for scripts/render_homebrew_cask.py."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import render_homebrew_cask  # noqa: E402


class RenderHomebrewCaskTests(unittest.TestCase):
    def test_renders_valid_dual_arch_cask_from_sidecars(self) -> None:
        sha_arm = "a" * 64
        sha_x64 = "b" * 64
        with tempfile.TemporaryDirectory() as tmp:
            d = pathlib.Path(tmp)
            (d / "Retty-1.4.0-arm64.dmg.sha256").write_text(
                f"{sha_arm}  Retty-1.4.0-arm64.dmg\n", encoding="ascii"
            )
            (d / "Retty-1.4.0-x86_64.dmg.sha256").write_text(
                f"{sha_x64}  Retty-1.4.0-x86_64.dmg\n", encoding="ascii"
            )
            a = render_homebrew_cask.read_sidecar_sha(
                d / "Retty-1.4.0-arm64.dmg.sha256", "Retty-1.4.0-arm64.dmg"
            )
            b = render_homebrew_cask.read_sidecar_sha(
                d / "Retty-1.4.0-x86_64.dmg.sha256", "Retty-1.4.0-x86_64.dmg"
            )
            rb = render_homebrew_cask.render_cask("1.4.0", a, b)
            self.assertIn('cask "retty" do', rb)
            self.assertIn('version "1.4.0"', rb)
            self.assertIn(sha_arm, rb)
            self.assertIn(sha_x64, rb)
            self.assertIn("strategy :github_latest", rb)
            self.assertIn("depends_on macos: :monterey", rb)
            self.assertIn("postflight_steps do", rb)
            self.assertIn('run "/usr/bin/xattr"', rb)
            self.assertIn('"{{appdir}}/Retty.app"', rb)
            self.assertIn("must_succeed: false", rb)
            self.assertIn('uninstall quit: "dev.retty.desktop"', rb)
            self.assertIn("Retty.app/Contents/MacOS/retty", rb)
            self.assertIn("https://cyber-fishing.github.io/retty/", rb)
            # Ensure none of the deprecated Homebrew 7.x stanzas creep back in.
            self.assertNotIn("verified:", rb)
            self.assertNotIn('">= :monterey"', rb)
            self.assertNotIn("postflight do", rb)
            self.assertNotIn("system_command", rb)

    def test_rejects_mismatched_sidecar_filename(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = pathlib.Path(tmp) / "Retty-1.4.0-arm64.dmg.sha256"
            p.write_text(f"{'a' * 64}  wrong.dmg\n", encoding="ascii")
            with self.assertRaises(ValueError):
                render_homebrew_cask.read_sidecar_sha(p, "Retty-1.4.0-arm64.dmg")


if __name__ == "__main__":
    unittest.main()
