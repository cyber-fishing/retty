#!/usr/bin/env python3
"""Rust-stable monotonic coverage ratchet with Agent-legible 3-part diagnostics.

Designed for Retty's `cargo llvm-cov --json` output (line & region coverage on
stable Rust without requiring nightly branch instrumentation):
1. Enforces per-file AND directory-aggregated monotonic baselines (so splitting
   or refactoring files inside a protected core directory does not cause churn).
2. Hard-fails when ANY new 0%-covered `.rs` file is added inside a protected
   core directory (blocking the "open a new file to bypass the ratchet" loophole).
3. Fails gracefully with 3-part structured remediation on corrupt baseline or
   report JSON (never dumps a raw traceback).
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import sys
from typing import Any


_EXEC_ITEM_RE = re.compile(r"\b(?:fn\s+[A-Za-z_]|macro_rules!)")


def _strip_rust_comments(text: str) -> str:
    out: list[str] = []
    i = 0
    n = len(text)
    block_depth = 0
    while i < n:
        if block_depth > 0:
            if text[i : i + 2] == "/*":
                block_depth += 1
                i += 2
            elif text[i : i + 2] == "*/":
                block_depth -= 1
                i += 2
            else:
                i += 1
            continue
        if text[i : i + 2] == "//":
            nl = text.find("\n", i + 2)
            if nl == -1:
                break
            out.append("\n")
            i = nl + 1
        elif text[i : i + 2] == "/*":
            block_depth = 1
            i += 2
        else:
            out.append(text[i])
            i += 1
    return "".join(out)


def has_executable_rust_items(path: Path) -> bool:
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return True
    return bool(_EXEC_ITEM_RE.search(_strip_rust_comments(text)))


@dataclass(frozen=True)
class FileCoverage:
    path: str
    lines_covered: int
    lines_total: int
    regions_covered: int
    regions_total: int
    uncovered_lines: tuple[int, ...]

    @property
    def line_pct(self) -> float:
        if self.lines_total == 0:
            return 100.0
        return round(self.lines_covered * 100.0 / self.lines_total, 2)

    @property
    def region_pct(self) -> float:
        if self.regions_total == 0:
            return 100.0
        return round(self.regions_covered * 100.0 / self.regions_total, 2)


def normalize_path(raw_path: str, root: Path | None) -> str:
    candidate = raw_path.replace("\\", "/")
    if root is not None:
        root_resolved = root.resolve()
        try:
            p = Path(raw_path)
            if p.is_absolute():
                return p.resolve().relative_to(root_resolved).as_posix()
            return (root_resolved / p).resolve().relative_to(root_resolved).as_posix()
        except ValueError:
            pass
    while candidate.startswith("./"):
        candidate = candidate[2:]
    return candidate


def format_line_ranges(lines: tuple[int, ...] | list[int], max_ranges: int = 20) -> str:
    unique = sorted(set(lines))
    if not unique:
        return "(无)"
    ranges: list[str] = []
    start = prev = unique[0]
    for ln in unique[1:]:
        if ln == prev + 1:
            prev = ln
        else:
            ranges.append(f"L{start}" if start == prev else f"L{start}-L{prev}")
            start = prev = ln
    ranges.append(f"L{start}" if start == prev else f"L{start}-L{prev}")
    if len(ranges) > max_ranges:
        return f"{', '.join(ranges[:max_ranges])}, ... (共 {len(unique)} 行)"
    return ", ".join(ranges)


def _uncovered_lines_from_llvm_segments(segments: list[list[Any]]) -> tuple[int, ...]:
    if not segments:
        return ()
    by_line: dict[int, list[list[Any]]] = {}
    max_line = 0
    for seg in segments:
        if len(seg) < 5:
            continue
        ln = int(seg[0])
        by_line.setdefault(ln, []).append(seg)
        if ln > max_line:
            max_line = ln
    if max_line == 0:
        return ()

    uncovered: list[int] = []
    active_count: int | None = None
    for ln in range(min(by_line.keys()), max_line + 1):
        segs = by_line.get(ln)
        if not segs:
            if active_count == 0:
                uncovered.append(ln)
            continue
        line_counts: list[int] = []
        if int(segs[0][1]) > 1 and active_count is not None:
            line_counts.append(active_count)
        for seg in segs:
            count = int(seg[2])
            has_count = bool(seg[3])
            is_region_entry = bool(seg[4])
            is_gap = bool(seg[5]) if len(seg) >= 6 else False
            if has_count and not is_gap and is_region_entry:
                line_counts.append(count)
            if not has_count:
                active_count = None
            elif not is_gap:
                active_count = count
        if line_counts and max(line_counts) == 0:
            uncovered.append(ln)
    return tuple(uncovered)


def parse_llvm_cov(data: dict[str, Any], root: Path | None) -> dict[str, FileCoverage]:
    entries = data.get("data")
    if not isinstance(entries, list):
        raise ValueError("missing top-level `data` array in llvm-cov JSON")
    result: dict[str, FileCoverage] = {}
    for entry in entries:
        for file_obj in entry.get("files", []):
            raw_name = file_obj.get("filename", "")
            if not raw_name:
                continue
            path = normalize_path(raw_name, root)
            summary = file_obj.get("summary", {})
            lines_info = summary.get("lines", {})
            regions_info = summary.get("regions", {})
            result[path] = FileCoverage(
                path=path,
                lines_covered=int(lines_info.get("covered", 0)),
                lines_total=int(lines_info.get("count", 0)),
                regions_covered=int(regions_info.get("covered", 0)),
                regions_total=int(regions_info.get("count", 0)),
                uncovered_lines=_uncovered_lines_from_llvm_segments(file_obj.get("segments", [])),
            )
    return result


def discover_protected_rs_files(
    root: Path | None, protected_dirs: list[str], ignore_files: set[str]
) -> list[str]:
    if root is None:
        return []
    found: list[str] = []
    for raw_dir in protected_dirs:
        norm_dir = raw_dir.replace("\\", "/").lstrip("./").rstrip("/")
        disk_dir = root / norm_dir
        if not disk_dir.is_dir():
            continue
        for rs in sorted(disk_dir.rglob("*.rs")):
            rel = rs.relative_to(root).as_posix()
            if rel in ignore_files:
                continue
            found.append(rel)
    return found


def aggregate_dir(
    coverage: dict[str, FileCoverage], dir_prefix: str, ignore_files: set[str]
) -> tuple[float, float, int, list[FileCoverage]]:
    prefix = dir_prefix.replace("\\", "/").lstrip("./")
    if not prefix.endswith("/"):
        prefix += "/"
    matched = [
        fc
        for p, fc in sorted(coverage.items())
        if p.startswith(prefix) and p not in ignore_files
    ]
    lines_cov = sum(fc.lines_covered for fc in matched)
    lines_tot = sum(fc.lines_total for fc in matched)
    reg_cov = sum(fc.regions_covered for fc in matched)
    reg_tot = sum(fc.regions_total for fc in matched)
    line_pct = 100.0 if lines_tot == 0 else round(lines_cov * 100.0 / lines_tot, 2)
    reg_pct = 100.0 if reg_tot == 0 else round(reg_cov * 100.0 / reg_tot, 2)
    return line_pct, reg_pct, len(matched), matched


def check_ratchet(
    coverage: dict[str, FileCoverage],
    baseline: dict[str, Any],
    *,
    root: Path | None,
    tolerance: float = 0.0,
) -> tuple[list[str], list[str]]:
    failures: list[str] = []
    improvements: list[str] = []

    protected_dirs = [str(d) for d in baseline.get("protected_dirs", [])]
    ignore_files = {str(p).replace("\\", "/") for p in baseline.get("ignore_files", [])}
    dir_baselines: dict[str, Any] = baseline.get("directories", {})
    file_baselines: dict[str, Any] = baseline.get("files", {})

    # 1. Intercept ANY newly added 0%-covered `.rs` file inside protected core directories.
    disk_files = discover_protected_rs_files(root, protected_dirs, ignore_files)
    all_protected = set(disk_files)
    for raw_dir in protected_dirs:
        prefix = raw_dir.replace("\\", "/").lstrip("./")
        if not prefix.endswith("/"):
            prefix += "/"
        for p in coverage:
            if p.startswith(prefix) and p not in ignore_files:
                all_protected.add(p)

    for rel_path in sorted(all_protected):
        fc = coverage.get(rel_path)
        if fc is None:
            if root is not None and not has_executable_rust_items(root / rel_path):
                continue
            failures.append(
                "\n".join(
                    [
                        f"[COVERAGE-RATCHET FAIL] {rel_path}",
                        "- 状态: 受保护核心目录下新增文件在覆盖率报告中为 0 覆盖 (未编入测试或从未执行)",
                        "- 修复指引: 为该核心模块补齐单测/图行走测试，禁止通过新建未测试文件绕过覆盖率棘轮。",
                    ]
                )
            )
        elif fc.lines_total > 0 and fc.lines_covered == 0:
            failures.append(
                "\n".join(
                    [
                        f"[COVERAGE-RATCHET FAIL] {rel_path}",
                        f"- 当前行覆盖率: 0.0% (0/{fc.lines_total} 行被执行)",
                        f"- 未覆盖行号: {format_line_ranges(fc.uncovered_lines)}",
                        "- 修复指引: 为该核心文件补充程序图边或单元测试；若是死代码，请直接删除。",
                    ]
                )
            )

    # 2. Check directory-aggregated baselines (resilient to healthy file splits).
    for dir_key, entry in sorted(dir_baselines.items()):
        base_line = float(entry["line_pct"])
        base_region = float(entry["region_pct"]) if "region_pct" in entry else None
        cur_line, cur_region, count, matched = aggregate_dir(coverage, dir_key, ignore_files)
        if count == 0:
            failures.append(
                "\n".join(
                    [
                        f"[COVERAGE-RATCHET FAIL] {dir_key}",
                        "- 状态: 覆盖率报告中未命中该受保护目录的任何文件",
                        "- 修复指引: 确认 `cargo llvm-cov` 覆盖了该 crate/目录，未跳过相关测试目标。",
                    ]
                )
            )
            continue
        if cur_line + tolerance < base_line:
            drop = round(base_line - cur_line, 2)
            worst = sorted(matched, key=lambda f: f.line_pct)[:3]
            worst_desc = "; ".join(
                f"{f.path} ({f.line_pct:.1f}%, {format_line_ranges(f.uncovered_lines, 5)})"
                for f in worst
            )
            failures.append(
                "\n".join(
                    [
                        f"[COVERAGE-RATCHET FAIL] {dir_key}",
                        f"- 目录聚合行覆盖率: {cur_line:.2f}% < 基线 {base_line:.2f}% (下降 {drop:.2f}%)",
                        f"- 最低覆盖文件: {worst_desc}",
                        "- 修复指引: 检查未覆盖分支是否属于新增边界/故障路径；若是，请在程序图行走器补边；若不可达，请删除死代码。",
                    ]
                )
            )
        elif cur_line > base_line:
            improvements.append(
                f"[COVERAGE-RATCHET UP] {dir_key}: 目录行覆盖率 {base_line:.2f}% -> {cur_line:.2f}%"
            )

        if base_region is not None:
            if cur_region + tolerance < base_region:
                drop = round(base_region - cur_region, 2)
                failures.append(
                    "\n".join(
                        [
                            f"[COVERAGE-RATCHET FAIL] {dir_key}",
                            f"- 目录聚合区域覆盖率: {cur_region:.2f}% < 基线 {base_region:.2f}% (下降 {drop:.2f}%)",
                            "- 修复指引: 补齐未命中的条件分支（程序图边或边界单测），或删掉不可达代码。",
                        ]
                    )
                )
            elif cur_region > base_region:
                improvements.append(
                    f"[COVERAGE-RATCHET UP] {dir_key}: 目录区域覆盖率 {base_region:.2f}% -> {cur_region:.2f}%"
                )

    # 3. Check per-file baselines.
    for rel_path, entry in sorted(file_baselines.items()):
        base_line = float(entry["line_pct"])
        base_region = float(entry["region_pct"]) if "region_pct" in entry else None
        fc = coverage.get(rel_path)
        if fc is None:
            failures.append(
                "\n".join(
                    [
                        f"[COVERAGE-RATCHET FAIL] {rel_path}",
                        "- 状态: 覆盖率报告中缺少该受保护文件",
                        "- 修复指引: 若已重命名或拆分到受保护目录，请经人工确认后更新基线 JSON；否则检查测试目标是否漏跑。",
                    ]
                )
            )
            continue
        if fc.line_pct + tolerance < base_line:
            drop = round(base_line - fc.line_pct, 2)
            failures.append(
                "\n".join(
                    [
                        f"[COVERAGE-RATCHET FAIL] {rel_path}",
                        f"- 当前行覆盖率: {fc.line_pct:.2f}% < 基线 {base_line:.2f}% (下降 {drop:.2f}%)",
                        f"- 未覆盖行号: {format_line_ranges(fc.uncovered_lines)}",
                        "- 修复指引: 检查上述未覆盖行是否属新增边界/故障路径；若是，请在 graph walker 补边；若不可达，请删除死代码。",
                    ]
                )
            )
        elif fc.line_pct > base_line:
            improvements.append(
                f"[COVERAGE-RATCHET UP] {rel_path}: 行覆盖率 {base_line:.2f}% -> {fc.line_pct:.2f}%"
            )

        if base_region is not None:
            if fc.region_pct + tolerance < base_region:
                drop = round(base_region - fc.region_pct, 2)
                failures.append(
                    "\n".join(
                        [
                            f"[COVERAGE-RATCHET FAIL] {rel_path}",
                            f"- 当前区域覆盖率: {fc.region_pct:.2f}% < 基线 {base_region:.2f}% (下降 {drop:.2f}%)",
                            f"- 未覆盖行号: {format_line_ranges(fc.uncovered_lines)}",
                            "- 修复指引: 为未命中区域补齐图边或边界单测，或删除冗余分支。",
                        ]
                    )
                )
            elif fc.region_pct > base_region:
                improvements.append(
                    f"[COVERAGE-RATCHET UP] {rel_path}: 区域覆盖率 {base_region:.2f}% -> {fc.region_pct:.2f}%"
                )

    return failures, improvements


def build_updated_baseline(
    coverage: dict[str, FileCoverage],
    existing: dict[str, Any],
    *,
    allow_decrease: bool,
) -> tuple[dict[str, Any], list[str]]:
    regressions: list[str] = []
    ignore_files = {str(p).replace("\\", "/") for p in existing.get("ignore_files", [])}
    next_dirs: dict[str, Any] = {}
    for dir_key, entry in sorted(existing.get("directories", {}).items()):
        base_line = float(entry["line_pct"])
        base_region = float(entry["region_pct"]) if "region_pct" in entry else None
        cur_line, cur_region, count, _ = aggregate_dir(coverage, dir_key, ignore_files)
        if count == 0:
            regressions.append(f"{dir_key}: 报告中缺失该目录，拒绝静默移除")
            next_dirs[dir_key] = entry
            continue
        out_line = cur_line
        if cur_line < base_line and not allow_decrease:
            regressions.append(f"{dir_key}: 行覆盖率 {cur_line:.2f}% < 基线 {base_line:.2f}% (拒绝静默下调)")
            out_line = base_line
        out_entry: dict[str, float] = {"line_pct": round(out_line, 2)}
        if base_region is not None:
            out_region = cur_region
            if cur_region < base_region and not allow_decrease:
                regressions.append(
                    f"{dir_key}: 区域覆盖率 {cur_region:.2f}% < 基线 {base_region:.2f}% (拒绝静默下调)"
                )
                out_region = base_region
            out_entry["region_pct"] = round(out_region, 2)
        next_dirs[dir_key] = out_entry

    next_files: dict[str, Any] = {}
    for rel_path, entry in sorted(existing.get("files", {}).items()):
        base_line = float(entry["line_pct"])
        base_region = float(entry["region_pct"]) if "region_pct" in entry else None
        fc = coverage.get(rel_path)
        if fc is None:
            if allow_decrease:
                continue
            regressions.append(f"{rel_path}: 报告中缺失，未传 --allow-decrease 拒绝移除")
            next_files[rel_path] = entry
            continue
        out_line = fc.line_pct
        if fc.line_pct < base_line and not allow_decrease:
            regressions.append(
                f"{rel_path}: 行覆盖率 {fc.line_pct:.2f}% < 基线 {base_line:.2f}% (拒绝静默下调)"
            )
            out_line = base_line
        out_entry = {"line_pct": round(out_line, 2)}
        if base_region is not None:
            out_region = fc.region_pct
            if fc.region_pct < base_region and not allow_decrease:
                regressions.append(
                    f"{rel_path}: 区域覆盖率 {fc.region_pct:.2f}% < 基线 {base_region:.2f}% (拒绝静默下调)"
                )
                out_region = base_region
            out_entry["region_pct"] = round(out_region, 2)
        next_files[rel_path] = out_entry

    updated = {
        "protected_dirs": list(existing.get("protected_dirs", [])),
        "ignore_files": sorted(ignore_files),
        "directories": next_dirs,
        "files": next_files,
    }
    return updated, regressions


def write_json_atomic(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    content = json.dumps(payload, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
    with tmp_path.open("w", encoding="utf-8") as fh:
        fh.write(content)
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp_path, path)


def load_json_safe(path: Path, label: str) -> tuple[dict[str, Any] | None, str | None]:
    if not path.exists():
        return (
            None,
            f"[COVERAGE-RATCHET FAIL] {path}\n"
            f"- 实测状态: 未找到{label}文件\n"
            f"- 修复指引: 确认路径正确且先生成覆盖率 JSON (`cargo llvm-cov --json`)。",
        )
    try:
        with path.open("r", encoding="utf-8") as fh:
            data = json.load(fh)
        if not isinstance(data, dict):
            raise ValueError("JSON root must be an object")
        return data, None
    except (OSError, ValueError) as err:
        return (
            None,
            f"[COVERAGE-RATCHET FAIL] {path}\n"
            f"- 实测状态: {label} JSON 损坏或不可读 ({err})\n"
            f"- 修复指引: 人工核对并修复 {path}，禁止静默清空或覆盖损坏的基线文件。",
        )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Rust-stable monotonic coverage ratchet for Retty core directories"
    )
    parser.add_argument("--report", required=True, type=Path, help="cargo llvm-cov --json output")
    parser.add_argument("--baseline", required=True, type=Path, help="Baseline JSON path")
    parser.add_argument("--root", type=Path, default=Path("."), help="Workspace root directory")
    parser.add_argument("--tolerance", type=float, default=0.0, help="Allowed percentage tolerance")
    parser.add_argument("--update", action="store_true", help="Ratchet baseline upward monotonically")
    parser.add_argument(
        "--allow-decrease",
        action="store_true",
        help="Explicitly allow lowering entries during --update (human-approved only)",
    )
    args = parser.parse_args(argv)

    report_data, err = load_json_safe(args.report, "覆盖率报告")
    if err or report_data is None:
        print(err, file=sys.stderr)
        return 1
    try:
        coverage = parse_llvm_cov(report_data, args.root)
    except ValueError as exc:
        print(
            f"[COVERAGE-RATCHET FAIL] {args.report}\n"
            f"- 实测状态: 非法 llvm-cov JSON 结构 ({exc})\n"
            "- 修复指引: 使用 `cargo llvm-cov --workspace --locked --json --output-path ...` 重新生成报告。",
            file=sys.stderr,
        )
        return 1

    baseline, err = load_json_safe(args.baseline, "覆盖率基线")
    if err or baseline is None:
        print(err, file=sys.stderr)
        return 1

    if args.update:
        updated, regressions = build_updated_baseline(
            coverage, baseline, allow_decrease=args.allow_decrease
        )
        if regressions:
            for msg in regressions:
                print(f"[COVERAGE-RATCHET FAIL] {msg}", file=sys.stderr)
            print(
                "- 修复指引: 先补齐图边/单测或删除死代码；仅在人工明确批准后才允许传 --allow-decrease。",
                file=sys.stderr,
            )
            return 1
        write_json_atomic(args.baseline, updated)
        print(f"[COVERAGE-RATCHET UPDATED] 已单调抬升覆盖率基线: {args.baseline}")
        return 0

    failures, improvements = check_ratchet(
        coverage, baseline, root=args.root, tolerance=args.tolerance
    )
    if failures:
        print("\n\n".join(failures), file=sys.stderr)
        return 1
    if improvements:
        print("\n".join(improvements))
        print("提示: 可运行 `--update` 将覆盖率基线单调拧高到新高度。")
    print("[COVERAGE-RATCHET PASS] 全部受保护核心目录与文件达到或超过基线，且无新增 0 覆盖文件。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
