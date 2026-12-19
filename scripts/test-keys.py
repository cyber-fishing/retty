#!/usr/bin/env python3
"""Exercise Kitty keyboard input through a real Retty window on private Xvfb.

Run on Linux from the Retty checkout with:

    RETTY_TEST_BUILD_DIR=target/debug python3 scripts/test-keys.py

Both direct and managed windows are tested by default. Set
RETTY_TEST_KEYS_MODES to "direct" or "managed" to limit a debugging run, and
RETTY_TEST_KEYS_TIMEOUT (seconds) to adjust synchronization timeouts. The build
directory and protocol expectations use the same defaults as test-terminal.py.
There are no dependencies beyond that existing X11 harness.

The probe uses an isolated HOME/config/runtime, no network, no clipboard queries,
and no user settings. Keys are delivered by XTest, never by writing their expected
bytes to the PTY. Only press events and Kitty flags 1 and 8 are covered; event
types, alternate keys, associated text, release events, and IME are outside this
test's scope.
"""
import json
import os
from pathlib import Path
import re
import runpy
import select
import subprocess
import sys
import tempfile
import time
import traceback
import tty


ROOT = Path(__file__).resolve().parent.parent
QUERY_FLAGS = b"\x1b[?u"
FLAGS_REPLY = re.compile(rb"\x1b\[\?([0-9]+)u")
READ_TIMEOUT = float(os.environ.get("RETTY_TEST_KEYS_TIMEOUT", "3"))

# Each case first performs its setup and queries the active flags. After the
# parent injects the key, the child queries again to delimit the raw key bytes.
# The alternate screen keeps legacy modified arrows from becoming scrollback
# shortcuts. Pushing replaces flags; popping restores the previous entry.
cases = [
    {
        "name": "alternate screen, initial legacy Enter",
        "setup": b"\x1b[?1049h",
        "keys": ("Return",),
        "flags": 0,
        "expected": b"\r",
    },
    {
        "name": "push >1u keeps unmodified Enter legacy",
        "setup": b"\x1b[>1u",
        "keys": ("Return",),
        "flags": 1,
        "expected": b"\r",
    },
    {
        "name": ">1u disambiguates Escape",
        "setup": b"",
        "keys": ("Escape",),
        "flags": 1,
        "expected": b"\x1b[27u",
    },
    {
        "name": ">1u disambiguates Ctrl+J",
        "setup": b"",
        "keys": ("Control_L", "j"),
        "flags": 1,
        "expected": b"\x1b[106;5u",
    },
    {
        "name": ">1u encodes Shift+Enter",
        "setup": b"",
        "keys": ("Shift_L", "Return"),
        "flags": 1,
        "expected": b"\x1b[13;2u",
    },
    {
        "name": ">1u encodes modified arrows",
        "setup": b"",
        "keys": ("Shift_L", "Up"),
        "flags": 1,
        "expected": b"\x1b[1;2A",
    },
    {
        "name": "push >8u reports Enter as an escape code",
        "setup": b"\x1b[>8u",
        "keys": ("Return",),
        "flags": 8,
        "expected": b"\x1b[13u",
    },
    {
        "name": ">8u reports Escape as an escape code",
        "setup": b"",
        "keys": ("Escape",),
        "flags": 8,
        "expected": b"\x1b[27u",
    },
    {
        "name": ">8u reports Ctrl+J as an escape code",
        "setup": b"",
        "keys": ("Control_L", "j"),
        "flags": 8,
        "expected": b"\x1b[106;5u",
    },
    {
        "name": ">8u preserves modified arrow encoding",
        "setup": b"",
        "keys": ("Alt_L", "Left"),
        "flags": 8,
        "expected": b"\x1b[1;3D",
    },
    {
        "name": "push >9u combines disambiguation and all-keys reporting",
        "setup": b"\x1b[>9u",
        "keys": ("Return",),
        "flags": 9,
        "expected": b"\x1b[13u",
    },
    {
        "name": ">9u Escape",
        "setup": b"",
        "keys": ("Escape",),
        "flags": 9,
        "expected": b"\x1b[27u",
    },
    {
        "name": ">9u Ctrl+J",
        "setup": b"",
        "keys": ("Control_L", "j"),
        "flags": 9,
        "expected": b"\x1b[106;5u",
    },
    {
        "name": ">9u modified arrows",
        "setup": b"",
        "keys": ("Control_L", "Right"),
        "flags": 9,
        "expected": b"\x1b[1;5C",
    },
    {
        "name": "one pop restores >8u",
        "setup": b"\x1b[<u",
        "keys": ("Return",),
        "flags": 8,
        "expected": b"\x1b[13u",
    },
    {
        "name": "second pop restores >1u",
        "setup": b"\x1b[<u",
        "keys": ("Return",),
        "flags": 1,
        "expected": b"\r",
    },
    {
        "name": "third pop restores legacy modified arrows",
        "setup": b"\x1b[<u",
        "keys": ("Shift_L", "Up"),
        "flags": 0,
        "expected": b"\x1b[1;2A",
    },
    {
        "name": "legacy Escape restored",
        "setup": b"",
        "keys": ("Escape",),
        "flags": 0,
        "expected": b"\x1b",
    },
    {
        "name": "legacy Enter restored",
        "setup": b"",
        "keys": ("Return",),
        "flags": 0,
        "expected": b"\r",
    },
    {
        "name": "legacy Ctrl+J restored to LF",
        "setup": b"",
        "keys": ("Control_L", "j"),
        "flags": 0,
        "expected": b"\n",
    },
    {
        "name": "legacy unmodified arrow restored",
        "setup": b"",
        "keys": ("Up",),
        "flags": 0,
        "expected": b"\x1b[A",
    },
    {
        "name": "leaving alternate screen retains main-screen legacy mode",
        "setup": b"\x1b[?1049l",
        "keys": ("Return",),
        "flags": 0,
        "expected": b"\r",
    },
]


def atomic_json(path, value):
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(json.dumps(value))
    temporary.replace(path)


def read_some(timeout):
    deadline = time.monotonic() + timeout
    while (remaining := deadline - time.monotonic()) > 0:
        if select.select([0], [], [], remaining)[0]:
            data = os.read(0, 4096)
            if data:
                return data
            raise EOFError("PTY closed while waiting for keyboard input")
    raise TimeoutError("timed out waiting for keyboard input")


def read_flags_reply(timeout, initial=b""):
    """Return (bytes before reply, active flags, raw reply), without chunk assumptions."""
    data = bytearray(initial)
    deadline = time.monotonic() + timeout
    while True:
        match = FLAGS_REPLY.search(data)
        if match:
            trailing = bytes(data[match.end():])
            if trailing:
                raise AssertionError(f"bytes after flags reply: {trailing!r}; all={bytes(data)!r}")
            return bytes(data[:match.start()]), int(match.group(1)), bytes(match.group())
        if len(data) > 8192:
            raise AssertionError(f"unbounded data before flags reply: {bytes(data)!r}")
        if (remaining := deadline - time.monotonic()) <= 0:
            raise TimeoutError(f"timed out waiting for flags reply; received {bytes(data)!r}")
        if select.select([0], [], [], remaining)[0]:
            chunk = os.read(0, 4096)
            if not chunk:
                raise EOFError(f"PTY closed before flags reply; received {bytes(data)!r}")
            data.extend(chunk)


def probe_scratchpad(home):
    """Bind from the actual PTY. No keystroke can reach it before explicit delivery."""
    cli = os.environ["RETTY_CLI"]
    binding = json.loads(subprocess.check_output(
        [cli, "register", "--ensure", "--name", "Key probe", "--json"], timeout=5))
    assert binding["session_id"] == os.environ["RETTY_SESSION_ID"]
    (home / "registered").touch()
    deadline = time.monotonic() + 10
    while not (home / "draft-written").exists():
        if time.monotonic() > deadline:
            raise TimeoutError("waiting for draft text")
        time.sleep(0.02)
    assert not select.select([0], [], [], 0.25)[0], "draft keystrokes leaked into the PTY"
    (home / "draft-isolated").touch()
    # Ctrl+Enter auto-submits (text + delayed CR) while keeping the Scratchpad open.
    submitted = read_some(READ_TIMEOUT)
    while select.select([0], [], [], 0.25)[0]:
        submitted += read_some(READ_TIMEOUT)
    assert submitted == b"draft42\r", f"unexpected auto-submit payload: {submitted!r}"
    (home / "draft-submitted").touch()
    deadline = time.monotonic() + 10
    while not (home / "insert-written").exists():
        if time.monotonic() > deadline:
            raise TimeoutError("waiting for insert-only draft text")
        time.sleep(0.02)
    assert not select.select([0], [], [], 0.25)[0], "second draft keystrokes leaked into the PTY"
    (home / "insert-isolated").touch()
    # Ctrl+Shift+Enter inserts without Enter and returns focus to the terminal.
    received = read_some(READ_TIMEOUT)
    while select.select([0], [], [], 0.25)[0]:
        received += read_some(READ_TIMEOUT)
    assert received == b"draft43", f"unexpected insertion or automatic submit: {received!r}"
    subprocess.run([cli, "agents", "--delete", binding["id"]], stdout=subprocess.DEVNULL,
                   check=True, timeout=5)
    (home / "draft-inserted").touch()


def child():
    results = {"term": os.getenv("TERM"), "cases": []}
    home = Path.home()
    try:
        tty.setraw(0)
        time.sleep(0.65)
        for index, case in enumerate(cases):
            os.write(1, case["setup"] + QUERY_FLAGS)
            extra, before, reply = read_flags_reply(READ_TIMEOUT)
            assert not extra, f"input preceded setup query for {case['name']}: {extra!r}"
            entry = {
                "name": case["name"],
                "flags": before,
                "query": reply.hex(),
            }
            (home / f"key-{index}").touch()

            first = read_some(READ_TIMEOUT)
            # This response is an ordered end marker. It avoids treating an
            # arbitrary os.read() chunk as exactly one key event.
            os.write(1, QUERY_FLAGS)
            key, after, reply = read_flags_reply(READ_TIMEOUT, first)
            entry.update({
                "key": key.hex(),
                "after_flags": after,
                "after_query": reply.hex(),
            })
            results["cases"].append(entry)
        atomic_json(home / "results.json", results)
        if os.environ.get("RETTY_KEYS_SCRATCHPAD") == "1":
            probe_scratchpad(home)
        # Keep the probe alive until the parent has collected and checked it.
        time.sleep(30)
    except Exception:
        atomic_json(home / "failure.json", {
            "traceback": traceback.format_exc(),
            "partial": results,
        })
        raise


def configured_timeout():
    value = float(os.environ.get("RETTY_TEST_KEYS_TIMEOUT", "12"))
    if value <= 0:
        raise ValueError("RETTY_TEST_KEYS_TIMEOUT must be positive")
    return value


def configured_modes():
    value = os.environ.get("RETTY_TEST_KEYS_MODES", "direct,managed")
    modes = [mode.strip() for mode in value.split(",") if mode.strip()]
    if not modes or any(mode not in ("direct", "managed") for mode in modes):
        raise ValueError("RETTY_TEST_KEYS_MODES must contain direct and/or managed")
    if len(set(modes)) != len(modes):
        raise ValueError("RETTY_TEST_KEYS_MODES contains a duplicate mode")
    return modes


def check_results(mode, results):
    actual = results["cases"]
    errors = []
    if len(actual) != len(cases):
        errors.append(f"expected {len(cases)} cases, got {len(actual)}")
    for index, (case, got) in enumerate(zip(cases, actual)):
        if got.get("name") != case["name"]:
            errors.append(f"case {index}: expected {case['name']!r}, got {got.get('name')!r}")
            continue
        expected_reply = f"\x1b[?{case['flags']}u".encode().hex()
        expected = {
            "flags": case["flags"],
            "after_flags": case["flags"],
            "query": expected_reply,
            "after_query": expected_reply,
            "key": case["expected"].hex(),
        }
        for field, wanted in expected.items():
            if got.get(field) != wanted:
                errors.append(
                    f"{case['name']}: {field} expected {wanted!r}, got {got.get(field)!r}"
                )
        key = bytes.fromhex(got.get("key", ""))
        print(
            f"{mode}: {case['name']}: flags {got.get('flags')} -> "
            f"{got.get('after_flags')}, key {key!r}",
            flush=True,
        )
    if errors:
        raise AssertionError(f"{mode} keyboard regressions:\n" + "\n".join(errors))


def run(mode, harness, build, timeout):
    wait_for = harness["wait_for"]
    request = harness["request"]
    with tempfile.TemporaryDirectory(prefix="retty-keys-", dir="/tmp") as directory:
        tmp = Path(directory)
        probe = tmp / "probe"
        probe.write_text(Path(__file__).read_text())
        probe.chmod(0o700)
        cfg_dir = tmp / "cfg"
        cfg_dir.mkdir(parents=True, exist_ok=True)
        # Keep auto-open disabled so this test explicitly exercises Ctrl+Shift+E opening the Scratchpad.
        (cfg_dir / "config.json").write_text(json.dumps({"auto_open_scratchpad": False}))
        socket_path = tmp / "retty/daemon.sock"
        env = dict(
            os.environ,
            HOME=directory,
            XDG_RUNTIME_DIR=directory,
            RETTY_CONFIG_DIR=str(cfg_dir),
            XDG_SESSION_TYPE="x11",
            SHELL=str(probe),
            RETTY_KEYS_PROBE_CHILD="1",
            RETTY_KEYS_SCRATCHPAD="1" if mode == "managed" else "0",
        )
        for name in (
            "RETTY_CLI", "RETTY_NO_DAEMON", "WAYLAND_DISPLAY", "RETTY_SOCKET",
            "XDG_CONFIG_HOME", "DBUS_SESSION_BUS_ADDRESS",
        ):
            env.pop(name, None)
        if mode == "direct":
            env["RETTY_NO_DAEMON"] = "1"

        app = subprocess.Popen([str(build / "retty")], env=env, cwd=directory)
        ui = None
        try:
            ui = harness["Desktop"]()
            failure_path = tmp / "failure.json"

            def raise_child_failure():
                if failure_path.exists():
                    failure = json.loads(failure_path.read_text())
                    raise AssertionError(f"{mode} probe failed:\n{failure['traceback']}")

            def wait_path(path, label):
                def ready():
                    raise_child_failure()
                    if app.poll() is not None:
                        raise AssertionError(f"{mode} Retty exited with {app.returncode}: {label}")
                    return path.exists()
                wait_for(ready, label, seconds=timeout)
                raise_child_failure()

            for index, case in enumerate(cases):
                wait_path(tmp / f"key-{index}", f"{mode}: {case['name']} negotiation")
                ui.keys(*case["keys"])
            wait_path(tmp / "results.json", f"{mode}: keyboard results")
            results = json.loads((tmp / "results.json").read_text())
            assert socket_path.exists() == (mode == "managed"), (
                f"{mode} daemon socket isolation failed"
            )
            check_results(mode, results)
            print(f"PASS {mode}: Kitty keyboard stack and exact raw key bytes", flush=True)
            if mode == "managed":
                wait_path(tmp / "registered", "register in managed terminal")
                time.sleep(0.5)  # Let the desktop process the registry event.
                ui.keys("Control_L", "Shift_L", "e")
                time.sleep(0.3)
                ui.type_text("draft42")
                (tmp / "draft-written").touch()
                wait_path(tmp / "draft-isolated", "scratchpad owns keyboard input")
                ui.keys("Control_L", "Return")
                wait_path(tmp / "draft-submitted", "draft auto-submitted with Enter while staying open")
                ui.type_text("draft43")
                (tmp / "insert-written").touch()
                wait_path(tmp / "insert-isolated", "scratchpad stays open and owns keyboard input")
                ui.keys("Control_L", "Shift_L", "Return")
                wait_path(tmp / "draft-inserted", "draft inserted once without Enter")
                print("PASS managed scratchpad focus, auto-submit, insertion and scoped revocation", flush=True)
        finally:
            failed = sys.exc_info()[0] is not None
            if ui is not None:
                ui.close()
            if app.poll() is None:
                app.terminate()
            try:
                app.wait(timeout=4)
            except subprocess.TimeoutExpired:
                app.kill()
                app.wait()
            if socket_path.exists():
                try:
                    request(socket_path, "shutdown", force=True)
                except (OSError, ValueError, KeyError, json.JSONDecodeError):
                    # Do not hide the keyboard result with secondary cleanup errors.
                    if not failed:
                        raise


def main():
    if sys.platform != "linux":
        raise SystemExit("scripts/test-keys.py requires Linux and Xvfb")
    build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", "target/release"))
    if not build.is_absolute():
        build = ROOT / build
    build = build.resolve()
    if not (build / "retty").is_file():
        raise SystemExit(f"Retty binary not found: {build / 'retty'} (build it first)")
    harness = runpy.run_path(str(ROOT / "scripts/test-desktop.py"))
    timeout = configured_timeout()
    for mode in configured_modes():
        run(mode, harness, build, timeout)


if __name__ == "__main__":
    if os.environ.get("RETTY_KEYS_PROBE_CHILD") == "1" and Path(__file__) == Path.home() / "probe":
        child()
    else:
        # No option can direct synthetic keys at the user's existing display.
        subprocess.run([
            "xvfb-run", "-a", "-s", "-screen 0 1280x800x24",
            sys.executable, "-c",
            "import runpy,sys; runpy.run_path(sys.argv[1], run_name='__xvfb__')",
            str(Path(__file__).resolve()),
        ], check=True)
elif __name__ == "__xvfb__":
    main()
