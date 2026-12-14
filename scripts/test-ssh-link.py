"""Private SSH link simulator for test-ssh.sh's loopback fixture.

Defaults add 30 ms each way and cap each downstream connection at 2 MiB/s.
Packets are delayed concurrently, so latency does not depend on packet size.
All settings are optional environment variables (bytes/ms, 0 disables a limit):

RETTY_TEST_DELAY_MS, RETTY_TEST_UPLOAD_DELAY_MS, RETTY_TEST_DOWNLOAD_DELAY_MS
RETTY_TEST_JITTER_MS (seeded separately per direction with RETTY_TEST_JITTER_SEED)
RETTY_TEST_UPLOAD_BPS, RETTY_TEST_DOWNLOAD_BPS, RETTY_TEST_QUEUE_PACKETS
RETTY_TEST_LINK_STATS (write one JSON report per proxy, suffixed with its PID)
RETTY_TEST_WIRE (retain the original downstream encrypted-byte counter)
"""
import json
import os
import queue
import random
import signal
import socket
import sys
import threading
import time
import atexit


def setting(name, default):
    return float(os.getenv(name, str(default)))


stats_path = os.getenv("RETTY_TEST_LINK_STATS")
stats_lock = threading.Lock()
stats = {
    "pid": os.getpid(),
    "sealed": False,
    "cpu_seconds": 0.0,
    "finished": {"upload": False, "download": False},
    **{
        direction: {
            "bytes": 0,
            "packets": 0,
            "peak_queue_packets": 0,
            "peak_queue_bytes": 0,
        }
        for direction in ("upload", "download")
    },
}


def save_stats():
    if not stats_path:
        return
    path = f"{stats_path}.{os.getpid()}.json"
    temporary = f"{path}.{threading.get_ident()}.tmp"
    stats["cpu_seconds"] = time.process_time()
    with open(temporary, "w") as output:
        json.dump(stats, output, sort_keys=True)
    os.replace(temporary, path)


def interrupted(signum, frame):
    raise SystemExit(128 + signum)


def seal_stats():
    # The main/download relay has drained before normal interpreter exit. SSH
    # may leave the upload daemon blocked on a descriptor it already closed at
    # the other end, so the sealed snapshot is the process-level completion mark.
    stats["sealed"] = True
    save_stats()


# OpenSSH can reap ProxyCommand independently of the shell process. Keep an
# atomic recent snapshot and convert ordinary termination into Python cleanup;
# the collector also rejects absent, empty or unsealed reports.
signal.signal(signal.SIGTERM, interrupted)
signal.signal(signal.SIGHUP, interrupted)
atexit.register(seal_stats)
save_stats()


def relay(read, write, direction, delay_ms=30, jitter_ms=0, limit=0):
    capacity = max(1, int(setting("RETTY_TEST_QUEUE_PACKETS", 64)))
    pending = queue.Queue(maxsize=capacity)
    queued_bytes = 0
    jitter = random.Random(
        int(setting("RETTY_TEST_JITTER_SEED", 14)) + (direction == "download")
    )

    def collect():
        nonlocal queued_bytes
        try:
            while data := read(16384):
                deadline = time.monotonic() + (delay_ms + jitter.uniform(0, jitter_ms)) / 1000
                pending.put((deadline, data))
                with stats_lock:
                    queued_bytes += len(data)
                    report = stats[direction]
                    report["peak_queue_packets"] = max(
                        report["peak_queue_packets"], pending.qsize()
                    )
                    report["peak_queue_bytes"] = max(
                        report["peak_queue_bytes"], queued_bytes
                    )
        finally:
            pending.put(None)

    threading.Thread(target=collect, daemon=True).start()
    available = time.monotonic()
    last_save = available
    try:
        while packet := pending.get():
            deadline, data = packet
            with stats_lock:
                queued_bytes -= len(data)
            available = max(deadline, available) + (len(data) / limit if limit else 0)
            delay = available - time.monotonic()
            if delay > 0:
                time.sleep(delay)
            write(data)
            with stats_lock:
                stats[direction]["bytes"] += len(data)
                stats[direction]["packets"] += 1
                now = time.monotonic()
                if now - last_save >= 0.1:
                    save_stats()
                    last_save = now
    finally:
        with stats_lock:
            stats["finished"][direction] = True
            save_stats()


with socket.create_connection(("127.0.0.1", int(sys.argv[1]))) as conn:
    conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    common_delay = setting("RETTY_TEST_DELAY_MS", 30)
    common_jitter = setting("RETTY_TEST_JITTER_MS", 0)

    def upload():
        relay(
            lambda size: os.read(0, size),
            conn.sendall,
            "upload",
            setting("RETTY_TEST_UPLOAD_DELAY_MS", common_delay),
            common_jitter,
            setting("RETTY_TEST_UPLOAD_BPS", 0),
        )
        conn.shutdown(socket.SHUT_WR)

    counter = os.getenv("RETTY_TEST_WIRE")
    total = 0

    def deliver(data):
        global total
        if counter:
            total += len(data)
            # Count encrypted bytes without retaining the traffic.
            with open(counter, "ab") as count:
                count.truncate(total)
        while data:
            data = data[os.write(1, data):]

    threading.Thread(target=upload, daemon=True).start()
    relay(
        conn.recv,
        deliver,
        "download",
        setting("RETTY_TEST_DOWNLOAD_DELAY_MS", common_delay),
        common_jitter,
        setting("RETTY_TEST_DOWNLOAD_BPS", 2 * 1024 * 1024),
    )
