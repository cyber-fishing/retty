"""Compare SSH compression using the private test-ssh.sh fixture only."""
import gzip
import hashlib
import os
from pathlib import Path
import statistics
import subprocess
import time

config = Path(os.environ["RETTY_TEST_SSH_CONFIG"])
directory = config.parent
if config.name != "client" or not directory.name.startswith("retty-test.") or directory.parent != Path("/tmp"):
    raise ValueError("expected test-ssh.sh's temporary config")

length = 4 * 1024 * 1024
screen = b"\033[1;36m[workspace]\033[0m  cargo test --workspace --locked\r\n"
text = (screen * (length // len(screen) + 1))[:length]
packed = gzip.compress(os.urandom(length), compresslevel=1)
for mode in ["no", "yes"]:
    counter = directory / ("wire-" + mode)
    samples = []
    log = directory / ("debug-" + mode)
    with subprocess.Popen(
        ["ssh", "-v", "-E", str(log), "-F", str(config), "-oBatchMode=yes",
         "-oCompression=" + mode, "-T", "retty-test", "exec cat"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, env={**os.environ, "RETTY_TEST_WIRE": str(counter)}
    ) as p:
        for _ in range(21):
            start = time.monotonic()
            p.stdin.write(b"x")
            p.stdin.flush()
            assert p.stdout.read(1) == b"x"
            samples.append(1000 * (time.monotonic() - start))
        print(f"compression={mode}, echo p50={statistics.median(samples[1:]):.1f} ms "
              f"max={max(samples[1:]):.1f} ms")
        for name, data in (("text", text), ("gzip", packed)):
            start = time.monotonic()
            wire = counter.stat().st_size
            digest = hashlib.sha256()
            # Bound the echo pipeline to avoid pipe deadlock in either direction.
            for i in range(0, len(data), 128 * 1024):
                block = data[i:i + 128 * 1024]
                p.stdin.write(block)
                p.stdin.flush()
                digest.update(p.stdout.read(len(block)))
            assert digest.digest() == hashlib.sha256(data).digest()
            received = counter.stat().st_size - wire
            print(f"{name}: {received} bytes on wire / {len(data)} original "
                  f"({100 * received / len(data):.2f}%), {time.monotonic() - start:.2f} s")
        p.stdin.close()
        assert p.wait(timeout=8) == 0
    if mode == "yes":
        assert "compression: zlib" in log.read_text()
