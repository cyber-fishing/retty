#!/usr/bin/env python3
"""Monotonic line-count ratchet preventing oversized Shell files from growing further."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys


def count_lines(path: Path) -> int:
    with path.open("rb") as fh:
        return sum(1 for _ in fh)


def check_lines(
    root: Path, baseline: dict[str, int]
) -> tuple[list[str], list[str]]:
    failures: list[str] = []
    improvements: list[str] = []
    for rel_path, max_lines in sorted(baseline.items()):
        target = root / rel_path
        if not target.is_file():
            improvements.append(f"[FILE-LINES DOWN] {rel_path}: 文件已拆出或移除 (原上限 {max_lines} 行)")
            continue
        actual = count_lines(target)
        if actual > max_lines:
            over = actual - max_lines
            failures.append(
                "\n".join(
                    [
                        f"[FILE-LINES-RATCHET FAIL] {rel_path}",
                        f"- 当前行数: {actual} 行 > 基线 {max_lines} 行 (超出 +{over} 行)",
                        "- 修复指引: 请将新增状态逻辑抽入 `retty-core` 纯核或拆分独立子模块，禁止继续膨胀巨型 Shell 文件。",
                    ]
                )
            )
        elif actual < max_lines:
            improvements.append(
                f"[FILE-LINES DOWN] {rel_path}: {max_lines} -> {actual} 行 (-{max_lines - actual})"
            )
    return failures, improvements


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Monotonic max-line ratchet for large Shell files")
    parser.add_argument("--baseline", required=True, type=Path, help="Line-count baseline JSON")
    parser.add_argument("--root", type=Path, default=Path("."), help="Workspace root")
    parser.add_argument("--update", action="store_true", help="Ratchet limits downward monotonically")
    args = parser.parse_args(argv)

    try:
        with args.baseline.open("r", encoding="utf-8") as fh:
            raw = json.load(fh)
        if not isinstance(raw, dict) or not all(isinstance(v, int) for v in raw.values()):
            raise ValueError("baseline must map relative paths to integer max line counts")
    except (OSError, ValueError) as err:
        print(
            f"[FILE-LINES-RATCHET FAIL] {args.baseline}\n"
            f"- 实测状态: 行数基线 JSON 损坏或不可读 ({err})\n"
            "- 修复指引: 修复基线 JSON 格式，禁止静默绕过检查。",
            file=sys.stderr,
        )
        return 1

    if args.update:
        updated: dict[str, int] = {}
        regressions: list[str] = []
        for rel_path, max_lines in sorted(raw.items()):
            target = args.root / rel_path
            if not target.is_file():
                continue
            actual = count_lines(target)
            if actual > max_lines:
                regressions.append(f"{rel_path}: {actual} > {max_lines}")
                updated[rel_path] = max_lines
            else:
                updated[rel_path] = actual
        if regressions:
            print(
                f"[FILE-LINES-RATCHET FAIL] 拒绝调高上限: {', '.join(regressions)}\n"
                "- 修复指引: 先将超出上限的文件拆小，再更新基线。",
                file=sys.stderr,
            )
            return 1
        tmp = args.baseline.with_name(f".{args.baseline.name}.{os.getpid()}.tmp")
        with tmp.open("w", encoding="utf-8") as fh:
            fh.write(json.dumps(updated, indent=2, sort_keys=True) + "\n")
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, args.baseline)
        print(f"[FILE-LINES-RATCHET UPDATED] 已单调收紧 {len(updated)} 个文件的行数上限。")
        return 0

    failures, improvements = check_lines(args.root, raw)
    if failures:
        print("\n\n".join(failures), file=sys.stderr)
        return 1
    if improvements:
        print("\n".join(improvements))
        print("提示: 可运行 `--update` 将文件行数棘轮单调拧紧。")
    print(f"[FILE-LINES-RATCHET PASS] {len(raw)} 个受保护大文件均未超出基线行数。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
