#!/usr/bin/env python3
"""Measure terminal input/refresh budgets without real hosts, accounts or output data.

Run from the checkout, for example:
  python3 scripts/test-terminal-performance.py --output target/perf-after.json
  python3 scripts/test-terminal-performance.py --modes direct,managed --samples 60
  python3 scripts/test-terminal-performance.py --baseline target/perf-before.json

SSH uses scripts/test-ssh.sh's generated loopback-only sshd and temporary keys.
The Rust benchmark enforces its thresholds and records build/window/load metadata.
"""
import argparse
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent


def hardware():
    cpu = platform.processor()
    cpuinfo = Path("/proc/cpuinfo")
    if not cpu and cpuinfo.is_file():
        for line in cpuinfo.read_text(errors="replace").splitlines():
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    return {"system": platform.platform(), "cpu": cpu or "unknown",
            "logical_cpus": os.cpu_count()}


def run(command, env):
    result = subprocess.run(command, cwd=ROOT, env=env, text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if result.returncode:
        print(result.stdout, file=sys.stderr)
        raise SystemExit(result.returncode)
    return result.stdout


def measure(mode, samples, release, temporary):
    report = temporary / f"{mode}.json"
    env = dict(os.environ, RETTY_PERF_MODE=mode, RETTY_PERF_SAMPLES=str(samples),
               RETTY_PERF_JSON=str(report))
    env.setdefault("CARGO_TARGET_DIR", "./target")
    env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
    env.setdefault("CARGO_BUILD_JOBS", "2")
    if mode == "ssh":
        # The existing fixture builds the matching daemon, generates temporary
        # keys and destroys the loopback server before returning.
        env["RETTY_PERF_RELEASE"] = "1" if release else "0"
        command = ["scripts/test-ssh.sh"]
    else:
        command = ["cargo", "test", "--locked", "--offline", "-p", "retty"]
        if release:
            command.append("--release")
        command += ["terminal_output_performance_budget", "--", "--ignored",
                    "--nocapture", "--test-threads=1"]
    run(command, env)
    return json.loads(report.read_text())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--modes", default="direct,managed,ssh",
                        help="comma-separated direct,managed,ssh (default: all)")
    parser.add_argument("--samples", type=int, default=40,
                        help="visible echo samples per mode, minimum 10")
    parser.add_argument("--release", action="store_true",
                        help="optimized desktop and daemon for all modes")
    parser.add_argument("--output", default="target/terminal-performance.json")
    parser.add_argument("--baseline", help="previous aggregate report for deltas")
    args = parser.parse_args()
    modes = args.modes.split(",")
    if not modes or any(mode not in {"direct", "managed", "ssh"} for mode in modes):
        parser.error("--modes must contain only direct, managed and ssh")
    if args.samples < 10:
        parser.error("--samples must be at least 10")
    baseline = json.loads(Path(args.baseline).read_text()) if args.baseline else None
    aggregate = {"hardware": hardware(), "results": {}}
    with tempfile.TemporaryDirectory(prefix="retty-perf-report-") as directory:
        for mode in modes:
            result = measure(mode, args.samples, args.release, Path(directory))
            if baseline and mode in baseline.get("results", {}):
                old = baseline["results"][mode]
                result["baseline_delta"] = {
                    "input_p95_ms": result["input_echo_ms"]["p95"] - old["input_echo_ms"]["p95"],
                    "input_p99_ms": result["input_echo_ms"]["p99"] - old["input_echo_ms"]["p99"],
                    "longest_frame_ms": result["frame_ms"]["max"] - old["frame_ms"]["max"],
                }
            aggregate["results"][mode] = result
            print(f"PASS {mode}: input p50/p95/p99 "
                  f"{result['input_echo_ms']['p50']:.2f}/{result['input_echo_ms']['p95']:.2f}/"
                  f"{result['input_echo_ms']['p99']:.2f} ms; longest frame "
                  f"{result['frame_ms']['max']:.2f} ms; headless loop "
                  f"{result['runtime_frames_per_second']:.1f} Hz", flush=True)
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(aggregate, indent=2, ensure_ascii=False) + "\n")
    print(f"Report: {output}")


if __name__ == "__main__":
    main()
