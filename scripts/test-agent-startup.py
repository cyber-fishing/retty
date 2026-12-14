#!/usr/bin/env python3
"""Start installed agent CLIs without credentials, network, or user configuration.

Only the executable, /usr, and a fresh writable HOME are visible in each bwrap.
The test never answers a prompt or opens a login URL. Output is reduced to
startup status and the names of a small whitelist of terminal queries.
"""
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import runpy
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time
import tty


ROOT = Path(__file__).resolve().parent.parent
AGENTS = ("claude", "codex", "agy")
STARTUP_SECONDS = 35
PROBE_SECONDS = 12
PROBE_QUIET_SECONDS = 3.0
PROBES = (
    (b"\x1b]11;?\x1b\\", "OSC 11 (ST)"),
    (b"\x1b]11;?\x07", "OSC 11 (BEL)"),
    (b"\x1b[>7u", "CSI >7u"),
    (b"\x1b[>5u", "CSI >5u"),
    (b"\x1b[?u", "CSI ?u"),
)
WELCOME_MARKERS = (
    "welcome",
    "log in",
    "login",
    "sign in",
    "get started",
    "authentication",
    "authenticate",
)


class StartupError(Exception):
    """An error whose message is safe to include in the sanitized report."""


def sandbox_command(bwrap, binary, name, home):
    """The agent itself is always /name inside a new network/user namespace."""
    return [
        str(bwrap),
        "--unshare-all",
        "--die-with-parent",
        "--clearenv",
        "--ro-bind", "/usr", "/usr",
        "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib",
        "--symlink", "usr/lib64", "/lib64",
        "--dir", "/home",
        "--bind", str(home), "/home/agent",
        "--tmpfs", "/tmp",
        "--proc", "/proc",
        "--dev", "/dev",
        "--ro-bind", str(binary), f"/{name}",
        "--setenv", "HOME", "/home/agent",
        "--setenv", "PATH", "/usr/bin:/bin",
        "--setenv", "SHELL", "/bin/sh",
        "--setenv", "TERM", "xterm-256color",
        "--setenv", "LANG", "C.UTF-8",
        "--chdir", "/home/agent",
        f"/{name}",
    ]


def fresh_home(parent, label):
    home = parent / label
    home.mkdir(mode=0o700)
    return home


def is_welcome_or_login(lines):
    text = "\n".join(lines).casefold()
    return any(marker in text for marker in WELCOME_MARKERS)


def stop_group(pid):
    """Terminate a private process group, then reap its direct child."""
    for sig, timeout in ((signal.SIGTERM, 3), (signal.SIGKILL, 3)):
        try:
            os.killpg(pid, sig)
        except ProcessLookupError:
            pass
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                done, _ = os.waitpid(pid, os.WNOHANG)
            except ChildProcessError:
                return
            if done == pid:
                return
            time.sleep(0.05)
    raise StartupError("could not reap an isolated startup process")


def capture_probes(bwrap, binary, name, home):
    """Fork a raw PTY and retain only complete, exact whitelisted queries.

    A small prefix matcher handles queries split across reads. All nonmatching
    bytes are discarded immediately and are never included in logs or errors.
    """
    master, slave = pty.openpty()
    try:
        tty.setraw(slave)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        pid = os.fork()
    except Exception:
        os.close(master)
        os.close(slave)
        raise
    if pid == 0:
        try:
            os.close(master)
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            for fd in (0, 1, 2):
                os.dup2(slave, fd)
            if slave > 2:
                os.close(slave)
            # Do not expose the harness's sockets or files through /proc/self/fd.
            for entry in os.listdir("/proc/self/fd"):
                if entry.isdecimal() and int(entry) > 2:
                    try:
                        os.close(int(entry))
                    except OSError:
                        pass
            tty.setraw(0)
            argv = sandbox_command(bwrap, binary, name, home)
            os.execve(str(bwrap), argv, {"PATH": "/usr/bin:/bin", "LANG": "C"})
        except BaseException:
            os._exit(126)

    os.close(slave)
    found = []
    pending = b""
    deadline = time.monotonic() + PROBE_SECONDS
    last_output = None
    try:
        while time.monotonic() < deadline:
            now = time.monotonic()
            if last_output is not None and now - last_output >= PROBE_QUIET_SECONDS:
                break
            ready, _, _ = select.select([master], [], [], min(0.1, deadline - now))
            if not ready:
                continue
            try:
                data = os.read(master, 4096)
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            if not data:
                break
            last_output = time.monotonic()
            pending += data
            while pending:
                for sequence, label in PROBES:
                    if pending.startswith(sequence):
                        found.append(label)
                        pending = pending[len(sequence):]
                        break
                else:
                    if any(sequence.startswith(pending) for sequence, _ in PROBES):
                        break
                    pending = pending[1:]
    finally:
        os.close(master)
        stop_group(pid)
    return found


def stop_daemon(server, path, request):
    # The public daemon owns a separate PTY-holder process group. Normally its
    # shutdown is forwarded; contact our private holder directly if it is not.
    for socket_path in (path, Path(f"{path}.h")):
        if socket_path.exists():
            try:
                request(socket_path, "shutdown", force=True)
            except (OSError, AssertionError, ValueError, json.JSONDecodeError):
                pass
    if server.poll() is None:
        try:
            server.wait(timeout=6)
        except subprocess.TimeoutExpired:
            pass
    if server.poll() is None:
        try:
            os.killpg(server.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            server.wait(timeout=3)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(server.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            server.wait(timeout=3)


def managed_startup(bwrap, binary, name, home, daemon, harness):
    wait_for, request = harness["wait_for"], harness["request"]
    with tempfile.TemporaryDirectory(prefix=f"retty-{name}-daemon-") as directory:
        runtime = Path(directory)
        path = runtime / "daemon.sock"
        env = {
            "HOME": str(home),
            "PATH": "/usr/bin:/bin",
            "SHELL": "/bin/sh",
            "TERM": "xterm-256color",
            "LANG": "C.UTF-8",
            "XDG_RUNTIME_DIR": str(runtime),
            "RETTY_CONFIG_DIR": str(runtime / "config"),
        }
        server = subprocess.Popen(
            [str(daemon), "--socket", str(path)],
            cwd=runtime,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        try:
            wait_for(path.is_socket, f"{name} test daemon startup", seconds=10)
            session = request(
                path,
                "create",
                cwd=str(home),
                size={"rows": 40, "cols": 120},
                shell=str(bwrap),
                args=sandbox_command(bwrap, binary, name, home)[1:],
            )["created"]["id"]

            def ready():
                sessions = request(path, "list")["sessions"]
                info = next((item for item in sessions if item["id"] == session), None)
                if info is None:
                    raise StartupError(f"{name}: session disappeared before startup completed")
                if info["status"] != "running":
                    raise StartupError(f"{name}: executable exited before a welcome/login screen")
                lines = request(path, "history", id=session, range=None)["lines"]
                return is_welcome_or_login(lines)

            wait_for(ready, f"{name} welcome/login screen", seconds=STARTUP_SECONDS)
        finally:
            stop_daemon(server, path, request)


def installed_executable(name):
    candidate = shutil.which(name)
    if candidate is None:
        return None
    try:
        executable = Path(candidate).resolve(strict=True)
    except OSError as error:
        raise StartupError(f"{name}: installed executable could not be resolved") from error
    if not executable.is_file() or not os.access(executable, os.X_OK):
        raise StartupError(f"{name}: PATH entry is not a regular executable")
    return executable


def main():
    if sys.platform != "linux":
        print("SKIP agent startup: Linux and bwrap are required")
        return 0
    bwrap = shutil.which("bwrap")
    if bwrap is None:
        print("SKIP agent startup: bwrap is not installed")
        return 0
    bwrap = Path(bwrap).resolve(strict=True)

    installed = []
    failed = False
    for name in AGENTS:
        try:
            binary = installed_executable(name)
        except StartupError as error:
            print(f"FAIL {name}: {error}")
            failed = True
            continue
        if binary is None:
            print(f"SKIP {name}: not installed")
        else:
            installed.append((name, binary))
    if not installed:
        return 1 if failed else 0

    build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", "target/release"))
    if not build.is_absolute():
        build = ROOT / build
    daemon = (build / "retty-daemon").resolve()
    if not daemon.is_file() or not os.access(daemon, os.X_OK):
        print("FAIL agent startup: target/release/retty-daemon is not built")
        return 1
    harness = runpy.run_path(str(ROOT / "scripts" / "test-desktop.py"))

    for name, binary in installed:
        try:
            with tempfile.TemporaryDirectory(prefix=f"retty-{name}-homes-") as directory:
                root = Path(directory)
                probes = capture_probes(
                    bwrap, binary, name, fresh_home(root, "probe-home"))
                managed_startup(
                    bwrap, binary, name, fresh_home(root, "daemon-home"), daemon, harness)
            probe_report = ", ".join(dict.fromkeys(probes)) if probes else "none"
            print(f"PASS {name}: welcome/login screen; probes: {probe_report}")
        except (StartupError, TimeoutError) as error:
            print(f"FAIL {name}: {error}")
            failed = True
        except Exception as error:
            # Daemon responses and OS errors can contain arbitrary text. Keep
            # the report useful without risking terminal output or login URLs.
            print(f"FAIL {name}: {type(error).__name__} (details suppressed)")
            failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
