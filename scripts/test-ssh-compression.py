"""Compare SSH compression using only test-ssh.sh's private loopback fixture.

Reports idle and concurrent-transfer echo p50/p95/p99, encrypted downstream
bytes, CPU and proxy queue peaks. Default-fixture review budget: concurrent
p95 <= 250 ms, p99 <= 500 ms; investigate a >20% same-host regression before
merge rather than treating the budget as a portable CI timing assertion.
"""
import gzip
import hashlib
import json
import os
from pathlib import Path
import resource
import statistics
import subprocess
import threading
import time

config = Path(os.environ["RETTY_TEST_SSH_CONFIG"])
directory = config.parent
if config.name != "client" or not directory.name.startswith("retty-test.") or directory.parent != Path("/tmp"):
    raise ValueError("expected test-ssh.sh's temporary config")

length = 4 * 1024 * 1024
screen = b"\033[1;36m[workspace]\033[0m  cargo test --workspace --locked\r\n"
text = (screen * (length // len(screen) + 1))[:length]
packed = gzip.compress(os.urandom(length), compresslevel=1)


def cpu_seconds():
    children = resource.getrusage(resource.RUSAGE_CHILDREN)
    return time.process_time() + children.ru_utime + children.ru_stime


def wire_bytes(counter):
    return counter.stat().st_size if counter.exists() else 0


def distribution(samples):
    ordered = sorted(samples)
    percentile = lambda percent: ordered[max(0, (len(ordered) * percent + 99) // 100 - 1)]
    return {
        "p50_ms": statistics.median(ordered),
        "p95_ms": percentile(95),
        "p99_ms": percentile(99),
        "max_ms": ordered[-1],
    }


def echo(p, counter, count):
    cpu = cpu_seconds()
    wire = wire_bytes(counter)
    samples = []
    for index in range(count + 1):
        start = time.monotonic()
        p.stdin.write(b"x")
        p.stdin.flush()
        assert p.stdout.read(1) == b"x"
        if index:
            samples.append(1000 * (time.monotonic() - start))
    return {
        "samples": len(samples),
        **distribution(samples),
        "wire_bytes": wire_bytes(counter) - wire,
        "cpu_seconds": cpu_seconds() - cpu,
    }


def bulk(p, counter, data):
    start = time.monotonic()
    cpu = cpu_seconds()
    wire = wire_bytes(counter)
    digest = hashlib.sha256()
    # Bound the echo pipeline to avoid pipe deadlock in either direction.
    for i in range(0, len(data), 128 * 1024):
        block = data[i:i + 128 * 1024]
        p.stdin.write(block)
        p.stdin.flush()
        digest.update(p.stdout.read(len(block)))
    assert digest.digest() == hashlib.sha256(data).digest()
    return {
        "original_bytes": len(data),
        "wire_bytes": wire_bytes(counter) - wire,
        "seconds": time.monotonic() - start,
        "cpu_seconds": cpu_seconds() - cpu,
    }


def spawn(mode, counter, link_stats, label=""):
    return subprocess.Popen(
        ["ssh", "-v", "-E", str(directory / ("debug-" + mode + label)),
         "-F", str(config), "-oBatchMode=yes", "-oCompression=" + mode,
         "-T", "retty-test", "exec cat"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        env={**os.environ, "RETTY_TEST_WIRE": str(counter),
             "RETTY_TEST_LINK_STATS": str(link_stats)},
    )


def collect_proxy_reports(prefix, expected):
    deadline = time.monotonic() + 8
    reports = []
    while time.monotonic() < deadline:
        paths = list(directory.glob(f"{prefix}.*.json"))
        if len(paths) > expected:
            raise RuntimeError(f"unexpected extra ProxyCommand reports for {prefix}: {paths}")
        reports = [json.loads(path.read_text()) for path in paths]
        complete = len(reports) == expected and all(
            report["sealed"]
            and report["finished"]["download"]
            and all(report[direction]["bytes"] > 0 for direction in ("upload", "download"))
            for report in reports
        )
        if complete:
            return reports
        time.sleep(0.05)
    raise RuntimeError(
        f"missing, empty or unfinished ProxyCommand stats for {prefix}: "
        f"expected {expected}, got {reports}"
    )


reports = {}
for mode in ["no", "yes"]:
    counter = directory / ("wire-" + mode)
    link_stats = directory / ("link-" + mode)
    report = {"echo_idle": {}, "bulk": {}, "echo_concurrent_transfer": {}}
    mode_cpu = cpu_seconds()
    with spawn(mode, counter, link_stats) as p:
        report["echo_idle"] = echo(p, counter, 40)
        for name, data in (("text", text), ("gzip", packed)):
            report["bulk"][name] = bulk(p, counter, data)

        ready = threading.Event()
        errors = []

        def concurrent_transfer():
            try:
                with spawn(mode, directory / ("wire-" + mode + "-load"), link_stats, "-load") as busy:
                    for i in range(0, len(packed), 128 * 1024):
                        block = packed[i:i + 128 * 1024]
                        busy.stdin.write(block)
                        busy.stdin.flush()
                        assert busy.stdout.read(len(block)) == block
                        ready.set()
                    busy.stdin.close()
                    assert busy.wait(timeout=8) == 0
            except BaseException as error:
                errors.append(error)
                ready.set()

        worker = threading.Thread(target=concurrent_transfer)
        worker.start()
        assert ready.wait(timeout=8), "concurrent transfer did not start"
        report["echo_concurrent_transfer"] = echo(p, counter, 20)
        worker.join(timeout=12)
        assert not worker.is_alive(), "concurrent transfer stalled"
        if errors:
            raise errors[0]
        p.stdin.close()
        assert p.wait(timeout=8) == 0
    report["cpu_seconds"] = cpu_seconds() - mode_cpu
    if mode == "yes":
        assert "compression: zlib" in (directory / ("debug-" + mode)).read_text()

    queue_reports = collect_proxy_reports(f"link-{mode}", 2)
    report["proxy_cpu_seconds"] = sum(proxy["cpu_seconds"] for proxy in queue_reports)
    report["cpu_seconds"] += report["proxy_cpu_seconds"]
    report["queue"] = {
        direction: {
            "peak_packets": max((r[direction]["peak_queue_packets"] for r in queue_reports), default=0),
            "peak_bytes": max((r[direction]["peak_queue_bytes"] for r in queue_reports), default=0),
            "wire_bytes": sum(r[direction]["bytes"] for r in queue_reports),
        }
        for direction in ("upload", "download")
    }
    reports[mode] = report
    for name, result in (("idle", report["echo_idle"]),
                         ("concurrent", report["echo_concurrent_transfer"])):
        print(f"compression={mode} {name} echo n={result['samples']} "
              f"p50={result['p50_ms']:.1f} ms p95={result['p95_ms']:.1f} ms "
              f"p99={result['p99_ms']:.1f} ms wire={result['wire_bytes']} B "
              f"cpu={result['cpu_seconds']:.3f} s")
    for name, result in report["bulk"].items():
        print(f"compression={mode} {name}: {result['wire_bytes']} B on wire / "
              f"{result['original_bytes']} B original, {result['seconds']:.2f} s, "
              f"cpu={result['cpu_seconds']:.3f} s")
    print(f"compression={mode} queue={report['queue']} total_cpu={report['cpu_seconds']:.3f} s")

(directory / "compression-metrics.json").write_text(json.dumps(reports, indent=2, sort_keys=True))
