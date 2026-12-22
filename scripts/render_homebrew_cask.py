#!/usr/bin/env python3
"""Render a Homebrew Cask definition (`Casks/retty.rb`) from release SHA-256 sidecars.

Stdlib-only helper used both locally and by `.github/workflows/desktop-packages.yml`
to keep `cyber-fishing/homebrew-tap` in sync with GitHub Releases at zero cost.

Usage:
    python3 -I scripts/render_homebrew_cask.py v1.4.0 release-assets/
"""

from __future__ import annotations

import pathlib
import re
import sys

TAG_RE = re.compile(r"^v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}$")
SHA_LINE_RE = re.compile(r"^([0-9a-f]{64})  (\S+)\n?$")


def read_sidecar_sha(path: pathlib.Path, expected_name: str) -> str:
    text = path.read_text(encoding="ascii").strip()
    for line in text.splitlines():
        m = SHA_LINE_RE.match(line.strip())
        if m and m.group(2) == expected_name:
            return m.group(1)
    raise ValueError(f"invalid SHA-256 sidecar {path}: {text!r}")


def render_cask(version: str, sha_arm64: str, sha_x86_64: str) -> str:
    return f'''cask "retty" do
  arch arm: "arm64", intel: "x86_64"

  version "{version}"
  sha256 arm:   "{sha_arm64}",
         intel: "{sha_x86_64}"

  url "https://github.com/cyber-fishing/retty/releases/download/v#{{version}}/Retty-#{{version}}-#{{arch}}.dmg",
      verified: "github.com/cyber-fishing/retty/"
  name "Retty"
  desc "Native SSH terminal workspace with zero-config static daemon, persistent sessions, and Agent Scratchpad"
  homepage "https://cyber-fishing.github.io/retty/"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: ">= :monterey"

  app "Retty.app"
  binary "#{{appdir}}/Retty.app/Contents/MacOS/retty"

  postflight do
    # Retty macOS builds currently use local ad-hoc signing (not Apple notarized).
    # Clear quarantine only after Homebrew verifies the pinned SHA-256 above.
    system_command "/usr/bin/xattr",
                   args: ["-dr", "com.apple.quarantine", "#{{appdir}}/Retty.app"],
                   sudo: false,
                   must_succeed: false
  end

  zap trash: [
    "~/.config/retty",
    "~/Library/Preferences/dev.retty.desktop.plist",
  ]
end
'''


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print("usage: render_homebrew_cask.py <vX.Y.Z> <assets-dir>", file=sys.stderr)
        return 2
    tag = argv[1]
    if not TAG_RE.match(tag):
        print(f"invalid tag: {tag}", file=sys.stderr)
        return 2
    version = tag[1:]
    assets_dir = pathlib.Path(argv[2])
    arm_name = f"Retty-{version}-arm64.dmg"
    x64_name = f"Retty-{version}-x86_64.dmg"
    sha_arm64 = read_sidecar_sha(assets_dir / f"{arm_name}.sha256", arm_name)
    sha_x86_64 = read_sidecar_sha(assets_dir / f"{x64_name}.sha256", x64_name)
    sys.stdout.write(render_cask(version, sha_arm64, sha_x86_64))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
