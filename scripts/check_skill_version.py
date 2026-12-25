#!/usr/bin/env python3
"""Pre-release and CI version-parity gate for Retty Skill, crates, docs, and CLI.

Compatible with macOS system Python 3.9+ (stdlib only; no tomllib dependency).
Checks:
  1. Root Cargo.toml `[workspace.package] version` is valid SemVer.
  2. Root and all 5 member crates inherit `version.workspace = true` (or match exactly).
  3. `daemon/src/skill.rs` binds `env!("CARGO_PKG_VERSION")`, `retty_version`, `protocol`,
     and repository URL in `SKILL_MD` frontmatter.
  4. Docs/website version references agree with Cargo.toml.
  5. Optional `--tag vX.Y.Z` matches Cargo.toml.
  6. Optional `--retty-daemon-bin PATH` or `--cargo-check-cli` verifies live `skill --json`
     output (frontmatter, version, retty_version, repository, sha256).
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
from typing import Dict, List, Optional, Sequence, Tuple

EXPECTED_REPOSITORY = "https://github.com/cyber-fishing/retty"
MEMBER_CARGO_TOMLS = (
    "Cargo.toml",
    "core/Cargo.toml",
    "daemon/Cargo.toml",
    "net/Cargo.toml",
    "net-helper/Cargo.toml",
    "vt/Cargo.toml",
)

SECTION_RE = re.compile(r"^\s*\[([^\]]+)\]\s*(?:#.*)?$")
VERSION_KV_RE = re.compile(r'^\s*version\s*=\s*"([^"]+)"\s*(?:#.*)?$')
VERSION_WS_RE = re.compile(r"^\s*version\.workspace\s*=\s*true\s*(?:#.*)?$")
SEMVER_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$")
ARCH_VER_RE = re.compile(r"当前版本 `([0-9]+\.[0-9]+\.[0-9]+[^`]*)`")
CLI_VER_RE = re.compile(r"--version\s+v([0-9]+\.[0-9]+\.[0-9]+)")
DEB_VER_RE = re.compile(r"\bretty_([0-9]+\.[0-9]+\.[0-9]+)_")
MSI_VER_RE = re.compile(r"\bRetty-([0-9]+\.[0-9]+\.[0-9]+)-windows-")


def parse_workspace_version(cargo_toml: Path) -> Tuple[Optional[str], List[str]]:
    if not cargo_toml.is_file():
        return None, [f"missing Cargo.toml at {cargo_toml}"]
    in_section = False
    for line in cargo_toml.read_text(encoding="utf-8").splitlines():
        m = SECTION_RE.match(line)
        if m:
            in_section = m.group(1).strip() == "workspace.package"
            continue
        if in_section:
            kv = VERSION_KV_RE.match(line)
            if kv:
                version = kv.group(1).strip()
                if not SEMVER_RE.match(version):
                    return None, [f"invalid SemVer '{version}' in [workspace.package]"]
                return version, []
    return None, ["Cargo.toml is missing [workspace.package] version"]


def check_member_manifests(root: Path, expected: str) -> List[str]:
    errors: List[str] = []
    for rel in MEMBER_CARGO_TOMLS:
        path = root / rel
        if not path.is_file():
            errors.append(f"{rel}: file not found")
            continue
        in_pkg = False
        inherited = False
        explicit: Optional[str] = None
        for line in path.read_text(encoding="utf-8").splitlines():
            m = SECTION_RE.match(line)
            if m:
                in_pkg = m.group(1).strip() == "package"
                continue
            if not in_pkg:
                continue
            if VERSION_WS_RE.match(line):
                inherited = True
            kv = VERSION_KV_RE.match(line)
            if kv:
                explicit = kv.group(1).strip()
        if inherited:
            continue
        if explicit is None:
            errors.append(f"{rel}: [package] missing version.workspace = true")
        elif explicit != expected:
            errors.append(f"{rel}: [package] version is '{explicit}', expected '{expected}'")
    return errors


def check_skill_source(root: Path) -> List[str]:
    path = root / "daemon/src/skill.rs"
    if not path.is_file():
        return ["daemon/src/skill.rs: file not found"]
    text = path.read_text(encoding="utf-8")
    required = (
        'env!("CARGO_PKG_VERSION")',
        "retty_version:",
        "protocol:",
        f"repository: {EXPECTED_REPOSITORY}",
        "RETTY_AGENT_INTEGRATION=0",
    )
    return [
        f"daemon/src/skill.rs: missing required binding token `{token}`"
        for token in required
        if token not in text
    ]


def check_docs_and_website(root: Path, expected: str) -> List[str]:
    errors: List[str] = []
    arch = root / "docs/architecture.md"
    if not arch.is_file():
        errors.append("docs/architecture.md: file not found")
    else:
        m = ARCH_VER_RE.search(arch.read_text(encoding="utf-8"))
        if not m:
            errors.append("docs/architecture.md: missing `当前版本 `X.Y.Z`` marker")
        elif m.group(1) != expected:
            errors.append(
                f"docs/architecture.md: version '{m.group(1)}', expected '{expected}'"
            )

    pkg = root / "website/package.json"
    if pkg.is_file():
        data = json.loads(pkg.read_text(encoding="utf-8"))
        if data.get("version") != expected:
            errors.append(
                f"website/package.json: version '{data.get('version')}', expected '{expected}'"
            )

    lock = root / "website/package-lock.json"
    if lock.is_file():
        data = json.loads(lock.read_text(encoding="utf-8"))
        if data.get("version") != expected:
            errors.append(
                f"website/package-lock.json: version '{data.get('version')}', expected '{expected}'"
            )
        root_pkg = data.get("packages", {}).get("", {})
        if isinstance(root_pkg, dict) and root_pkg.get("version") != expected:
            errors.append(
                f"website/package-lock.json: packages[''].version '{root_pkg.get('version')}', expected '{expected}'"
            )

    for rel in ("website/getting-started.md", "website/en/getting-started.md"):
        path = root / rel
        if not path.is_file():
            errors.append(f"{rel}: file not found")
            continue
        text = path.read_text(encoding="utf-8")
        for label, pattern in (
            ("--version", CLI_VER_RE),
            ("deb", DEB_VER_RE),
            ("msi", MSI_VER_RE),
        ):
            found = pattern.findall(text)
            if not found:
                errors.append(f"{rel}: missing {label} version reference")
            for ver in found:
                if ver != expected:
                    errors.append(f"{rel}: {label} version '{ver}', expected '{expected}'")
    return errors


def parse_frontmatter(markdown: str) -> Tuple[Optional[Dict[str, str]], List[str]]:
    lines = markdown.splitlines()
    if not lines or lines[0].strip() != "---":
        return None, ["missing leading YAML frontmatter (`---`)"]
    end_idx = next((i for i in range(1, len(lines)) if lines[i].strip() == "---"), None)
    if end_idx is None:
        return None, ["unterminated YAML frontmatter"]
    meta: Dict[str, str] = {}
    for line in lines[1:end_idx]:
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or ":" not in stripped:
            continue
        key, raw_val = stripped.split(":", 1)
        val = raw_val.strip()
        if len(val) >= 2 and val[0] == val[-1] and val[0] in ('"', "'"):
            val = val[1:-1]
        meta[key.strip()] = val
    return meta, []


def check_cli_skill_json(cmd_prefix: Sequence[str], expected: str, cwd: Path) -> List[str]:
    cmd = list(cmd_prefix) + ["skill", "--json"]
    try:
        proc = subprocess.run(
            cmd,
            cwd=cwd,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    except OSError as exc:
        return [f"failed to launch {' '.join(cmd)}: {exc}"]
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        return [f"`{' '.join(cmd)}` exited {proc.returncode}: {detail}"]
    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        return [f"`{' '.join(cmd)}` emitted invalid JSON: {exc}"]
    if not isinstance(payload, dict):
        return ["skill --json root must be an object"]

    errors: List[str] = []
    if payload.get("version") != expected:
        errors.append(
            f"skill --json version '{payload.get('version')}', expected '{expected}'"
        )
    if payload.get("retty_version") != f"={expected}":
        errors.append(
            f"skill --json retty_version '{payload.get('retty_version')}', expected '={expected}'"
        )
    if payload.get("repository") != EXPECTED_REPOSITORY:
        errors.append(
            f"skill --json repository '{payload.get('repository')}', expected '{EXPECTED_REPOSITORY}'"
        )
    markdown = payload.get("markdown")
    if not isinstance(markdown, str) or not markdown.strip():
        return errors + ["skill --json missing `markdown` string"]
    digest = hashlib.sha256(markdown.encode("utf-8")).hexdigest()
    if payload.get("sha256") != digest:
        errors.append(f"skill --json sha256 mismatch: '{payload.get('sha256')}' != '{digest}'")
    meta, fm_errors = parse_frontmatter(markdown)
    if fm_errors or meta is None:
        return errors + [f"skill --json markdown: {msg}" for msg in fm_errors]
    if meta.get("version") != expected:
        errors.append(
            f"skill --json frontmatter version '{meta.get('version')}', expected '{expected}'"
        )
    if meta.get("retty_version") != f"={expected}":
        errors.append(
            f"skill --json frontmatter retty_version '{meta.get('retty_version')}', expected '={expected}'"
        )
    if meta.get("repository") != EXPECTED_REPOSITORY:
        errors.append(
            f"skill --json frontmatter repository '{meta.get('repository')}', expected '{EXPECTED_REPOSITORY}'"
        )
    protocol = payload.get("protocol")
    if not isinstance(protocol, int) or meta.get("protocol") != str(protocol):
        errors.append(
            f"skill --json protocol mismatch: payload={protocol!r} frontmatter={meta.get('protocol')!r}"
        )
    return errors


def check_repo(
    root: Path,
    *,
    tag: Optional[str] = None,
    daemon_bin: Optional[str] = None,
    cargo_check_cli: bool = False,
) -> Tuple[bool, List[str]]:
    version, cargo_errors = parse_workspace_version(root / "Cargo.toml")
    if cargo_errors or version is None:
        return False, [f"FAIL  [skill-version] {e}" for e in cargo_errors]
    errors: List[str] = []
    if tag is not None and tag != f"v{version}":
        errors.append(f"release tag '{tag}' does not match Cargo.toml 'v{version}'")
    errors.extend(check_member_manifests(root, version))
    errors.extend(check_skill_source(root))
    errors.extend(check_docs_and_website(root, version))
    cli_label = "skipped"
    if daemon_bin:
        errors.extend(check_cli_skill_json([daemon_bin], version, root))
        cli_label = daemon_bin
    elif cargo_check_cli:
        errors.extend(
            check_cli_skill_json(
                ["cargo", "run", "--locked", "--quiet", "-p", "retty-daemon", "--"],
                version,
                root,
            )
        )
        cli_label = "cargo-retty-daemon"
    if errors:
        return False, [f"FAIL  [skill-version] {e}" for e in errors]
    return True, [f"ok    skill & version parity (version={version}, cli={cli_label})"]


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--tag", default=None)
    parser.add_argument("--retty-daemon-bin", default=None)
    parser.add_argument("--cargo-check-cli", action="store_true")
    args = parser.parse_args(argv)
    ok, lines = check_repo(
        args.root,
        tag=args.tag,
        daemon_bin=args.retty_daemon_bin,
        cargo_check_cli=args.cargo_check_cli,
    )
    for line in lines:
        print(line, file=sys.stderr if not ok else sys.stdout)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
