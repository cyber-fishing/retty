#!/usr/bin/env python3
"""Upstream anomalyco/rune sync, bisect, and canary issue-report helper for Retty.

Stdlib-only helper used by `.github/workflows/rune-canary.yml`:
- `pinned`: read and validate the unified 40-char Rune commit SHA across all pins in `Cargo.toml`.
- `bump`: update all Rune dependency `rev` pins (`rune`, `rune-kit-core`, `rune-i18n`) in `Cargo.toml`.
- `bisect`: binary-search `pinned..target` in `anomalyco/rune` to pinpoint the exact
  upstream commit that broke a given verification command.
- `report-issue`: format a deduplicated Markdown alert for `cyber-fishing/retty` issues
  with failure logs, cross-platform status, bisected culprit commit, and next steps.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import shutil
import subprocess
import tempfile

RUNE_REPO_URL = "https://github.com/anomalyco/rune.git"
RUNE_PACKAGES = ("rune", "rune-kit-core", "rune-i18n")
EXPECTED_PIN_COUNT = 3

SHA_RE = re.compile(r"^[0-9a-f]{40}$")
PIN_RE = re.compile(
    r'(git\s*=\s*"https://github\.com/anomalyco/rune(?:\.git)?"[^\n]*?rev\s*=\s*")([0-9a-f]{40})(")'
)


def read_pinned_rev(cargo_toml_text: str) -> str:
    """Return the unified 40-char Rune SHA in `Cargo.toml`, or raise ValueError."""
    matches = PIN_RE.findall(cargo_toml_text)
    if len(matches) < EXPECTED_PIN_COUNT:
        raise ValueError(
            f"expected at least {EXPECTED_PIN_COUNT} anomalyco/rune rev pins in Cargo.toml, found {len(matches)}"
        )
    revs = {m[1] for m in matches}
    if len(revs) != 1:
        raise ValueError(f"drifted anomalyco/rune rev pins in Cargo.toml: {sorted(revs)}")
    return next(iter(revs))


def bump_cargo_toml(cargo_toml_text: str, target_rev: str) -> tuple[str, str]:
    """Return `(updated_text, previous_rev)` after rewriting all Rune pins to `target_rev`."""
    if not SHA_RE.match(target_rev):
        raise ValueError(f"target_rev must be a 40-char lowercase hex SHA, got: {target_rev!r}")
    prev_rev = read_pinned_rev(cargo_toml_text)
    updated, count = PIN_RE.subn(rf"\g<1>{target_rev}\g<3>", cargo_toml_text)
    if count < EXPECTED_PIN_COUNT:
        raise ValueError(f"updated only {count} pins (expected >= {EXPECTED_PIN_COUNT})")
    return updated, prev_rev


def run_cmd(cmd: list[str], cwd: pathlib.Path | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        check=False,
    )


def update_rune_lockfile(repo_root: pathlib.Path) -> subprocess.CompletedProcess[str]:
    cmd = ["cargo", "update"]
    for pkg in RUNE_PACKAGES:
        cmd.extend(["--package", pkg])
    return run_cmd(cmd, cwd=repo_root)


def tail_lines(text: str, max_lines: int = 45, max_chars: int = 3500) -> str:
    lines = [ln.rstrip() for ln in text.splitlines()]
    clipped = "\n".join(lines[-max_lines:]).strip()
    if len(clipped) > max_chars:
        clipped = "...(truncated)\n" + clipped[-max_chars:]
    return clipped


def cmd_pinned(args: argparse.Namespace) -> int:
    text = pathlib.Path(args.cargo).read_text(encoding="utf-8")
    print(read_pinned_rev(text))
    return 0


def cmd_bump(args: argparse.Namespace) -> int:
    cargo_path = pathlib.Path(args.cargo)
    original = cargo_path.read_text(encoding="utf-8")
    updated, prev = bump_cargo_toml(original, args.target_rev.strip().lower())
    cargo_path.write_text(updated, encoding="utf-8")
    print(f"bumped anomalyco/rune {prev[:8]} -> {args.target_rev[:8]}")
    return 0


def fetch_commit_range(pinned: str, target: str) -> tuple[list[dict[str, str]], pathlib.Path]:
    """Clone blobless metadata from anomalyco/rune and return first-parent commits in pinned..target."""
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="rune-bisect-"))
    clone = run_cmd(["git", "clone", "--filter=blob:none", "--no-checkout", RUNE_REPO_URL, str(tmp)])
    if clone.returncode != 0:
        shutil.rmtree(tmp, ignore_errors=True)
        raise RuntimeError(f"git clone failed:\n{tail_lines(clone.stdout)}")
    rev_list = run_cmd(
        [
            "git",
            "rev-list",
            "--first-parent",
            "--reverse",
            "--format=%H\t%an\t%s",
            f"{pinned}..{target}",
        ],
        cwd=tmp,
    )
    if rev_list.returncode != 0:
        shutil.rmtree(tmp, ignore_errors=True)
        raise RuntimeError(f"git rev-list failed:\n{tail_lines(rev_list.stdout)}")
    commits: list[dict[str, str]] = []
    for line in rev_list.stdout.splitlines():
        if line.startswith("commit ") or not line.strip():
            continue
        parts = line.split("\t", 2)
        if len(parts) == 3 and SHA_RE.match(parts[0]):
            commits.append({"sha": parts[0], "author": parts[1], "subject": parts[2]})
    return commits, tmp


def binary_search_first_bad(
    commits: list[dict[str, str]],
    predicate,
    max_steps: int,
) -> tuple[dict[str, str] | None, int, str, bool]:
    """Return `(first_bad_commit, steps_used, last_failure_tail, exact)`."""
    if not commits:
        return None, 0, "", False
    if len(commits) == 1:
        ok, tail = predicate(commits[0]["sha"])
        return (None if ok else commits[0]), 1, tail, True

    lo = 0
    hi = len(commits) - 1
    steps = 0
    last_tail = ""
    while lo < hi and steps < max_steps:
        mid = (lo + hi) // 2
        steps += 1
        ok, tail = predicate(commits[mid]["sha"])
        if ok:
            lo = mid + 1
        else:
            hi = mid
            last_tail = tail
    return commits[lo], steps, last_tail, lo == hi


FAILED_TEST_RE = re.compile(r"^test\s+([A-Za-z0-9_:]+)\s+\.\.\.\s+FAILED$", re.MULTILINE)


def narrow_check_cmd(check_cmd: str, failure_log_text: str) -> str:
    """When `cargo test` fails on one specific test, narrow bisect to that single test."""
    stripped = check_cmd.strip()
    if not stripped.startswith("cargo test ") or "--exact" in stripped:
        return check_cmd
    failed = FAILED_TEST_RE.findall(failure_log_text)
    if len(failed) != 1:
        return check_cmd
    test_name = failed[0]
    if " -- " in stripped:
        before, after = stripped.split(" -- ", 1)
        if test_name in before.split():
            return f"{before} -- {after} --exact"
        return f"{before} {test_name} -- {after} --exact"
    return f"{stripped} {test_name} -- --exact"


def cmd_bisect(args: argparse.Namespace) -> int:
    repo_root = pathlib.Path(args.repo).resolve()
    cargo_path = repo_root / "Cargo.toml"
    lock_path = repo_root / "Cargo.lock"
    orig_cargo = cargo_path.read_text(encoding="utf-8")
    orig_lock = lock_path.read_text(encoding="utf-8")

    effective_cmd = args.check_cmd
    if args.failure_log and pathlib.Path(args.failure_log).is_file():
        log_text = pathlib.Path(args.failure_log).read_text(encoding="utf-8", errors="replace")
        effective_cmd = narrow_check_cmd(args.check_cmd, log_text)
        if effective_cmd != args.check_cmd:
            print(f"bisect narrowed command: {effective_cmd}")

    # Verify the pinned baseline first so a broken Retty main branch never wastes 45 minutes
    # bisecting anomalyco/rune only to file a false upstream regression alert.
    base_res = subprocess.run(
        ["bash", "-lc", effective_cmd],
        cwd=str(repo_root),
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        check=False,
    )
    if base_res.returncode != 0:
        payload = {
            "pinned": args.pinned,
            "target": args.target,
            "baseline_broken": True,
            "range_len": 0,
            "steps_tested": 0,
            "exact": False,
            "check_cmd": effective_cmd,
            "culprit": None,
            "failure_tail": tail_lines(base_res.stdout),
        }
        pathlib.Path(args.out).write_text(
            json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8"
        )
        print("bisect: pinned baseline itself fails; skipping upstream Rune bisect")
        return 0

    commits, tmp_dir = fetch_commit_range(args.pinned, args.target)
    try:

        def test_rev(sha: str) -> tuple[bool, str]:
            updated, _ = bump_cargo_toml(orig_cargo, sha)
            cargo_path.write_text(updated, encoding="utf-8")
            lock_path.write_text(orig_lock, encoding="utf-8")
            upd = update_rune_lockfile(repo_root)
            if upd.returncode != 0:
                return False, tail_lines(upd.stdout)
            res = subprocess.run(
                ["bash", "-lc", effective_cmd],
                cwd=str(repo_root),
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                check=False,
            )
            return res.returncode == 0, tail_lines(res.stdout)

        culprit, steps, failure_tail, exact = binary_search_first_bad(
            commits, test_rev, max(1, args.max_steps)
        )
        payload = {
            "pinned": args.pinned,
            "target": args.target,
            "baseline_broken": False,
            "range_len": len(commits),
            "steps_tested": steps,
            "exact": exact,
            "check_cmd": effective_cmd,
            "culprit": culprit,
            "failure_tail": failure_tail,
        }
        out_path = pathlib.Path(args.out)
        out_path.write_text(json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8")
        if culprit:
            print(
                f"bisect ({'exact' if exact else 'narrowed'} in {steps} steps / {len(commits)} commits): "
                f"{culprit['sha'][:10]} {culprit['subject']}"
            )
        else:
            print("bisect: no failing commit found in range")
        return 0
    finally:
        cargo_path.write_text(orig_cargo, encoding="utf-8")
        lock_path.write_text(orig_lock, encoding="utf-8")
        shutil.rmtree(tmp_dir, ignore_errors=True)


def render_issue_markdown(
    *,
    pinned: str,
    target: str,
    run_url: str,
    prepare_result: str,
    linux_result: str,
    macos_result: str,
    windows_result: str,
    bisect_data: dict | None,
    failure_logs: dict[str, str],
) -> tuple[str, str]:
    """Return `(title, body_markdown)` for the deduplicated `rune-canary` issue."""
    culprit = (bisect_data or {}).get("culprit")
    short_tag = culprit["sha"][:8] if culprit else target[:8]
    title = f"[Rune Canary] Upstream anomalyco/rune regression ({short_tag})"

    lines: list[str] = [
        f"<!-- rune-canary-sha:{target} -->",
        "上游 `anomalyco/rune` 自动同步与 UI 几何回归扫描发现问题，本次**已拦截自动合入 `main`**。",
        "",
        "## 概览",
        "",
        f"- **当前锁定版本**：[`{pinned[:10]}`](https://github.com/anomalyco/rune/commit/{pinned})",
        f"- **上游最新提交**：[`{target[:10]}`](https://github.com/anomalyco/rune/commit/{target})",
        f"- **上游提交对比**：https://github.com/anomalyco/rune/compare/{pinned[:10]}...{target[:10]}",
        f"- **失败流水线**：{run_url}",
        "",
        "| 阶段 / 平台 | 结果 |",
        "| --- | --- |",
        f"| Prepare (`Cargo.lock`) | `{prepare_result}` |",
        f"| Linux (Ratchet + Clippy + UI Layout Audit + Deep Monkey + Build) | `{linux_result}` |",
        f"| macOS arm64 (Clippy + Workspace + UI Layout Audit + Monkey) | `{macos_result}` |",
        f"| Windows x64 (Clippy + ConPTY + UI Layout Audit + Monkey + Build) | `{windows_result}` |",
    ]

    if (bisect_data or {}).get("baseline_broken"):
        lines.extend(
            [
                "",
                "## 基线诊断（非上游 Rune 回归）",
                "",
                f"- 当前锁定的基线提交 [`{pinned[:10]}`](https://github.com/anomalyco/rune/commit/{pinned}) **自身已无法通过** `{bisect_data.get('check_cmd', '')}`，说明本次失败源自 Retty `main` 基线问题而非上游 Rune 更新，已跳过上游二分。",
            ]
        )
        if bisect_data.get("failure_tail"):
            lines.extend(["", "```text", bisect_data["failure_tail"], "```"])
    elif culprit:
        exact_label = "精确定位" if bisect_data.get("exact") else "缩小范围"
        lines.extend(
            [
                "",
                f"## 自动 `git bisect` 结果（{exact_label}，{bisect_data.get('steps_tested', 0)} 步 / 共 {bisect_data.get('range_len', 0)} 个提交）",
                "",
                f"- **引入提交**：[`{culprit['sha'][:10]}`](https://github.com/anomalyco/rune/commit/{culprit['sha']}) — {culprit['subject']} (`{culprit['author']}`)",
                f"- **失败命令**：`{bisect_data.get('check_cmd', '')}`",
            ]
        )
        if bisect_data.get("failure_tail"):
            lines.extend(["", "```text", bisect_data["failure_tail"], "```"])

    for label, excerpt in sorted(failure_logs.items()):
        if not excerpt.strip():
            continue
        lines.extend(
            [
                "",
                f"<details><summary>{label} 失败日志节选</summary>",
                "",
                "```text",
                tail_lines(excerpt),
                "```",
                "",
                "</details>",
            ]
        )

    lines.extend(
        [
            "",
            "## 下一步",
            "",
            "- 若确认是上游 `anomalyco/rune` 回归，可直接基于上面的提交 SHA 与失败日志向上游提 Issue；",
            "- 若是上游预期 API 变更，请在 Retty 侧适配后合并；",
            "- 一旦上游后续提交修复并通过三平台全量校验，Canary 将自动合入最新 Rune 并关闭本 Issue。",
        ]
    )
    return title, "\n".join(lines) + "\n"


def cmd_report_issue(args: argparse.Namespace) -> int:
    bisect_data = None
    if args.bisect_json and pathlib.Path(args.bisect_json).is_file():
        bisect_data = json.loads(pathlib.Path(args.bisect_json).read_text(encoding="utf-8"))

    failure_logs: dict[str, str] = {}
    if args.logs_dir and pathlib.Path(args.logs_dir).is_dir():
        for p in sorted(pathlib.Path(args.logs_dir).rglob("*.log")):
            failure_logs[p.stem] = p.read_text(encoding="utf-8", errors="replace")

    title, body = render_issue_markdown(
        pinned=args.pinned,
        target=args.target,
        run_url=args.run_url,
        prepare_result=args.prepare,
        linux_result=args.linux,
        macos_result=args.macos,
        windows_result=args.windows,
        bisect_data=bisect_data,
        failure_logs=failure_logs,
    )
    pathlib.Path(args.out_title).write_text(title, encoding="utf-8")
    pathlib.Path(args.out_body).write_text(body, encoding="utf-8")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Retty upstream anomalyco/rune sync helper")
    sub = parser.add_subparsers(dest="command", required=True)

    p_pin = sub.add_parser("pinned", help="Print the currently pinned Rune SHA")
    p_pin.add_argument("--cargo", default="Cargo.toml")
    p_pin.set_defaults(func=cmd_pinned)

    p_bump = sub.add_parser("bump", help="Rewrite all Rune rev pins in Cargo.toml")
    p_bump.add_argument("target_rev")
    p_bump.add_argument("--cargo", default="Cargo.toml")
    p_bump.set_defaults(func=cmd_bump)

    p_bisect = sub.add_parser("bisect", help="Bisect pinned..target to find culprit Rune commit")
    p_bisect.add_argument("--repo", default=".")
    p_bisect.add_argument("--pinned", required=True)
    p_bisect.add_argument("--target", required=True)
    p_bisect.add_argument("--check-cmd", required=True)
    p_bisect.add_argument("--failure-log", default="")
    p_bisect.add_argument("--max-steps", type=int, default=8)
    p_bisect.add_argument("--out", required=True)
    p_bisect.set_defaults(func=cmd_bisect)

    p_rep = sub.add_parser("report-issue", help="Render deduplicated canary failure issue")
    p_rep.add_argument("--pinned", required=True)
    p_rep.add_argument("--target", required=True)
    p_rep.add_argument("--run-url", required=True)
    p_rep.add_argument("--prepare", default="unknown")
    p_rep.add_argument("--linux", default="unknown")
    p_rep.add_argument("--macos", default="unknown")
    p_rep.add_argument("--windows", default="unknown")
    p_rep.add_argument("--bisect-json", default="")
    p_rep.add_argument("--logs-dir", default="")
    p_rep.add_argument("--out-title", required=True)
    p_rep.add_argument("--out-body", required=True)
    p_rep.set_defaults(func=cmd_report_issue)
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
