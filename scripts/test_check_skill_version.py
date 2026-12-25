#!/usr/bin/env python3
"""Unit tests for scripts/check_skill_version.py."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import stat
import sys
import tempfile
import unittest

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import check_skill_version as csv_gate


def write_fixture_repo(root: Path, version: str = "1.7.0") -> None:
    (root / "Cargo.toml").write_text(
        f'[package]\nname = "retty"\nversion.workspace = true\n\n'
        f'[workspace]\nmembers = [".", "core", "daemon", "net", "net-helper", "vt"]\n\n'
        f'[workspace.package]\nversion = "{version}"\n',
        encoding="utf-8",
    )
    for crate in ("core", "daemon", "net", "net-helper", "vt"):
        d = root / crate
        d.mkdir(parents=True, exist_ok=True)
        (d / "Cargo.toml").write_text(
            f'[package]\nname = "retty-{crate}"\nversion.workspace = true\n',
            encoding="utf-8",
        )
    skill_rs = root / "daemon/src/skill.rs"
    skill_rs.parent.mkdir(parents=True, exist_ok=True)
    skill_rs.write_text(
        'pub const SKILL_MD: &str = concat!(env!("CARGO_PKG_VERSION"), '
        '"retty_version: protocol: repository: https://github.com/cyber-fishing/retty RETTY_AGENT_INTEGRATION=0");\n',
        encoding="utf-8",
    )
    docs = root / "docs"
    docs.mkdir(parents=True, exist_ok=True)
    (docs / "architecture.md").write_text(
        f"本文定义 Retty（当前版本 `{version}`，Daemon 协议 `17`）。\n",
        encoding="utf-8",
    )
    web = root / "website"
    (web / "en").mkdir(parents=True, exist_ok=True)
    (web / "package.json").write_text(json.dumps({"version": version}), encoding="utf-8")
    (web / "package-lock.json").write_text(
        json.dumps({"version": version, "packages": {"": {"version": version}}}),
        encoding="utf-8",
    )
    for rel in ("website/getting-started.md", "website/en/getting-started.md"):
        (root / rel).write_text(
            f"--version v{version}\nretty_{version}_amd64.deb\nRetty-{version}-windows-x86_64.msi\n",
            encoding="utf-8",
        )


def write_mock_cli(path: Path, version: str, *, protocol: int = 17, fm_version: str | None = None) -> None:
    fm_ver = fm_version or version
    md = (
        f'---\nname: retty\nversion: "{fm_ver}"\nretty_version: "={fm_ver}"\n'
        f'protocol: "{protocol}"\nrepository: https://github.com/cyber-fishing/retty\n---\n# Retty\n'
    )
    payload = {
        "version": version,
        "retty_version": f"={version}",
        "protocol": protocol,
        "repository": "https://github.com/cyber-fishing/retty",
        "sha256": hashlib.sha256(md.encode("utf-8")).hexdigest(),
        "markdown": md,
    }
    path.write_text(
        f"#!/usr/bin/env python3\nimport sys\nprint({json.dumps(json.dumps(payload))})\n",
        encoding="utf-8",
    )
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class CheckSkillVersionTests(unittest.TestCase):
    def test_valid_fixture_and_mock_cli_pass(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_fixture_repo(root, "1.7.0")
            cli = root / "mock-daemon"
            write_mock_cli(cli, "1.7.0")
            ok, lines = csv_gate.check_repo(root, tag="v1.7.0", daemon_bin=str(cli))
            self.assertTrue(ok, lines)

    def test_detects_website_drift_tag_mismatch_and_frontmatter_drift(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_fixture_repo(root, "1.7.0")
            (root / "website/getting-started.md").write_text(
                "--version v1.6.1\nretty_1.6.1_amd64.deb\nRetty-1.6.1-windows-x86_64.msi\n",
                encoding="utf-8",
            )
            cli = root / "mock-daemon"
            write_mock_cli(cli, "1.7.0", fm_version="1.6.1")
            ok, lines = csv_gate.check_repo(root, tag="v1.6.1", daemon_bin=str(cli))
            self.assertFalse(ok)
            joined = "\n".join(lines)
            self.assertIn("release tag 'v1.6.1'", joined)
            self.assertIn("website/getting-started.md", joined)
            self.assertIn("frontmatter version '1.6.1'", joined)


if __name__ == "__main__":
    unittest.main()
