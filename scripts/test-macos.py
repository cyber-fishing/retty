#!/usr/bin/env python3
"""Native macOS regression tests for the actual packaged Retty.app.

Only a logged-in macOS graphical session can run the suite. All input targets
the spawned PID, all URLs are private loopback fixtures, and every persistent
resource belongs to one private temporary directory. `--self-test` is the
portable fixture/syntax test and does not claim any native macOS coverage.
"""

import argparse
from datetime import datetime, timezone
import hashlib
import http.server
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import runpy
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

from importlib.util import module_from_spec, spec_from_file_location

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
FIXTURE_PATH = HERE / "test-macos-fixture.py"
NATIVE_SOURCE = HERE / "test-macos-native.m"
SPY_SOURCE = HERE / "test-macos-url-spy.m"
KEY_NAMES = {
    "return": ("return", "none"),
    "shift-return": ("return", "shift"),
    "alt-return": ("return", "alt"),
    "ctrl-return": ("return", "ctrl"),
    "ctrl-j": ("j", "ctrl"),
    "shift-up": ("up", "shift"),
    "ctrl-c": ("c", "ctrl"),
}


class Failure(Exception):
    pass


class Skipped(Exception):
    pass


def wait_for(predicate, label, seconds=12):
    deadline = time.monotonic() + seconds
    last_error = None
    while time.monotonic() < deadline:
        try:
            value = predicate()
            if value:
                return value
        except (OSError, Failure, ValueError) as error:
            last_error = error
        time.sleep(0.06)
    if isinstance(last_error, Skipped):
        raise last_error
    raise Failure(label)


def request(path, operation, **kwargs):
    payload = json.dumps({"op": operation, **kwargs}).encode()
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(4)
        stream.connect(str(path))
        stream.sendall(struct.pack("!BI", 1, len(payload)) + payload)
        header = read_exact(stream, 5)
        version, size = struct.unpack("!BI", header)
        if version != 1 or size > 16 * 1024 * 1024:
            raise Failure("Invalid daemon reply")
        reply = json.loads(read_exact(stream, size))
    if "error" in reply:
        raise Failure("Private daemon rejected a test request")
    return reply


def read_exact(stream, size):
    data = bytearray()
    while len(data) < size:
        chunk = stream.recv(size - len(data))
        if not chunk:
            raise Failure("Short private daemon reply")
        data.extend(chunk)
    return bytes(data)


def load_fixture():
    spec = spec_from_file_location("retty_macos_fixture", FIXTURE_PATH)
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


FIXTURE = load_fixture()


def spy_urls(path):
    """Read the spy's private binary log; never put these URLs in a report."""
    data = path.read_bytes() if path.exists() else b""
    urls = []
    offset = 0
    while offset < len(data):
        if offset + 4 > len(data):
            raise Failure("Truncated URL observation header")
        size = struct.unpack("!I", data[offset:offset + 4])[0]
        offset += 4
        if size == 0 or size > 16384 or offset + size > len(data):
            raise Failure("Invalid URL observation record")
        urls.append(data[offset:offset + size].decode("utf-8", errors="strict"))
        offset += size
    return urls


def receiver_path(url):
    parsed = urlsplit(url)
    if parsed.scheme != "http" or parsed.hostname != "127.0.0.1":
        raise Failure("Non-loopback test URL was generated")
    return parsed.path + (("?" + parsed.query) if parsed.query else "")


class Receiver:
    def __init__(self):
        self.requests = []
        receiver = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/favicon.ico":
                    self.send_response(204)
                    self.send_header("Cache-Control", "no-store")
                    self.end_headers()
                    return
                receiver.requests.append(self.path)
                body = (b"<!doctype html><meta charset=utf-8><title>Retty test</title>"
                        b"<p>Retty native loopback receiver: OK</p>")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Content-Security-Policy", "default-src 'none'")
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_port
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=3)


class Native:
    def __init__(self, root, env, architecture):
        self.root = root
        self.env = env
        self.architecture = architecture
        self.events = 0
        tools = root / "tools" if root.name != "tools" else root
        tools.mkdir(parents=True, exist_ok=True)
        self.helper = tools / "native-driver"
        self.spy = tools / "url-observer.dylib"
        self.compile(tools)

    def compile(self, tools):
        fingerprint = hashlib.sha256(self.architecture.encode() + b"\0" + NATIVE_SOURCE.read_bytes() + b"\0" + SPY_SOURCE.read_bytes()).hexdigest()
        marker = tools / "source.sha256"
        if self.helper.exists() and self.spy.exists() and marker.exists() and marker.read_text().strip() == fingerprint:
            return
        common = ["xcrun", "clang", "-fobjc-arc", "-Wall", "-Wextra", "-arch", self.architecture]
        helper_new = tools / "native-driver.new"
        spy_new = tools / "url-observer.new.dylib"
        subprocess.run(common + [str(NATIVE_SOURCE), "-framework", "Cocoa", "-framework",
                                 "ApplicationServices", "-o", str(helper_new)],
                       env=self.env, check=True, capture_output=True, text=True, timeout=60)
        subprocess.run(common + ["-dynamiclib", str(SPY_SOURCE), "-framework", "Cocoa",
                                 "-o", str(spy_new)],
                       env=self.env, check=True, capture_output=True, text=True, timeout=60)
        helper_new.replace(self.helper)
        spy_new.replace(self.spy)
        marker.write_text(fingerprint + "\n", encoding="ascii")

    def run(self, *arguments):
        try:
            completed = subprocess.run([str(self.helper), *map(str, arguments)],
                                       env=self.env, check=True, capture_output=True,
                                       text=True, timeout=20)
        except subprocess.CalledProcessError as error:
            message = error.stderr.lower()
            if "permission is unavailable" in message:
                raise Skipped("Accessibility/Input Monitoring permission is unavailable; no prompt was requested")
            if "requested backing scale" in message or "requested screen" in message:
                raise Skipped("Requested 1x/2x backing scale is not attached")
            raise Failure("Native helper rejected an operation")
        return json.loads(completed.stdout)

    def permissions(self):
        return self.run("permissions")

    def geometry(self, pid, scale=None):
        arguments = ["geometry", pid]
        if scale is not None:
            arguments.append(scale)
        return self.run(*arguments)

    def click(self, pid, point, modifiers="none"):
        self.run("click", pid, point[0], point[1], modifiers)
        self.events += 1

    def drag(self, pid, start, end, modifiers="none"):
        self.run("drag", pid, start[0], start[1], end[0], end[1], modifiers)
        self.events += 1

    def key(self, pid, key, modifiers="none"):
        self.run("key", pid, key, modifiers)
        self.events += 1

    def paste(self, pid, board, payload):
        self.run("paste", pid, board, payload)
        self.events += 1

    def clear_pasteboard(self, board):
        self.run("clear-pasteboard", board)


class Report:
    def __init__(self, app):
        self.app = app
        self.started = datetime.now(timezone.utc).isoformat()
        self.metadata = {}
        self.cases = []
        self.secrets = [str(app), str(ROOT), str(Path.home())]

    def add_root(self, root):
        self.secrets.append(str(root))

    def redact(self, text):
        text = str(text)
        for value in sorted(self.secrets, key=len, reverse=True):
            if value:
                text = text.replace(value, "<private-path>")
        text = re.sub(r"https?://[^\s'\"]+", "<test-url>", text)
        return text

    def case(self, scenario, name, scale, status, native_events=0, **details):
        clean = {"scenario": scenario, "case": name, "scale": scale,
                 "status": status, "native_events": native_events}
        for key, value in details.items():
            clean[key] = self.redact(value) if isinstance(value, str) else value
        self.cases.append(clean)
        print(f"{status.upper():4} {scenario}/{name} scale={scale or '-'} native={native_events}", flush=True)

    def run(self, scenario, name, scale, events, function):
        before = events()
        try:
            details = function() or {}
        except Skipped as error:
            self.case(scenario, name, scale, "skipped", events() - before, reason=str(error))
            return False
        except Exception as error:
            self.case(scenario, name, scale, "failed", events() - before,
                      reason=self.redact(error) or error.__class__.__name__)
            return False
        self.case(scenario, name, scale, "passed", events() - before, **details)
        return True

    def write(self, directory):
        directory.mkdir(parents=True, exist_ok=True)
        failed = any(case["status"] == "failed" for case in self.cases)
        skipped = any(case["status"] == "skipped" for case in self.cases)
        status = "failed" if failed else "skipped" if skipped else "passed"
        document = {
            "schema": 1,
            "status": status,
            "started_at": self.started,
            "environment": self.metadata,
            "automated": self.cases,
            "manual": {"status": "not_run", "checklist": "docs/macos-testing.md"},
        }
        # Defensive serialization check: private paths and URL payloads must not
        # silently leak through a nested detail added later.
        encoded = json.dumps(document, ensure_ascii=False, indent=2) + "\n"
        for secret in self.secrets:
            if secret and secret != "/":
                assert secret not in encoded, "private path in native report"
        assert not re.search(r"https?://", encoded), "URL in native report"
        (directory / "native-results.json").write_text(encoded, encoding="utf-8")
        print(f"REPORT {status}; JSON=native-results.json; manual=not_run", flush=True)
        return 3 if failed else 4 if skipped else 0


class AppSession:
    def __init__(self, runner, scenario, scale, old_daemon=None):
        self.runner = runner
        self.report = runner.report
        self.scenario = scenario
        self.scale = scale
        self.root = Path(tempfile.mkdtemp(prefix="retty-macos-", dir="/tmp"))
        self.report.add_root(self.root)
        self.home = self.root / "home"
        self.control = self.root / "control"
        self.runtime = self.root / "run"
        self.config = self.root / "config"
        for path in (self.home, self.control, self.runtime, self.config):
            path.mkdir(mode=0o700)
        self.socket_path = self.runtime / "retty" / "daemon.sock"
        self.spy_log = self.root / "urls.bin"
        self.board = f"dev.retty.native-test.{os.getpid()}.{time.time_ns()}"
        self.app = None
        self.old = None
        self.native = None
        self.geometry_data = None
        self.command_id = 0
        self.fixture = FIXTURE
        (self.config / "config.json").write_text(json.dumps({
            "persist_sessions": True,
            "show_tray": False,
            "reduce_motion": True,
        }), encoding="utf-8")
        self.shell = self.root / "fixture-shell"
        self.shell.write_bytes(FIXTURE_PATH.read_bytes())
        self.shell.chmod(0o700)
        self.env = runner.isolated_env(self.home, self.runtime, self.config)
        self.env.update({
            "SHELL": str(self.shell),
            "RETTY_TEST_CONTROL": str(self.control),
            "RETTY_TEST_PORT": str(runner.receiver.port),
            "RETTY_TEST_URL_SPY_LOG": str(self.spy_log),
            "RETTY_TEST_URL_MODE": "open" if runner.args.allow_browser else "observe",
            "RETTY_TEST_PASTEBOARD": self.board,
        })
        self.old_daemon = old_daemon
        self.old_build = None

    def start(self):
        if self.old_daemon is not None:
            self.old = subprocess.Popen([str(self.old_daemon), "--socket", str(self.socket_path)],
                                        env=self.env, cwd=self.home,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            wait_for(self.socket_path.is_socket, "Old private daemon did not start")
            old_info = request(self.socket_path, "hello")["hello"]
            self.old_build = old_info["build"]
            if old_info["build"] == self.runner.daemon_build:
                raise Failure("Old-daemon scenario requires a different daemon build")
            request(self.socket_path, "create", cwd=str(self.home),
                    size={"rows": 32, "cols": 100}, shell=str(self.shell), args=[])
            wait_for(lambda: list(self.control.glob("ready-*.json")),
                     "Old daemon did not retain a controlled shell")
        log = (self.root / "app.log").open("wb")
        env = dict(self.env, DYLD_INSERT_LIBRARIES=str(self.runner.native.spy))
        self.app = subprocess.Popen([str(self.runner.executable)], env=env, cwd=self.home,
                                    stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                    start_new_session=True)
        wait_for(self.socket_path.is_socket, "Bundled app did not create its private daemon")
        info = wait_for(lambda: (info if (info := request(self.socket_path, "hello")["hello"])["build"] == self.runner.daemon_build else None),
                        "Private daemon did not reach the bundled build", 15)
        if info["build"] != self.runner.daemon_build:
            raise Failure("Running daemon fingerprint differs from the bundle")
        self.runner.daemon_pid = info["pid"]
        self.native = self.runner.native
        self.geometry_data = wait_for(
            lambda: (value if "pane-primary" in (value := self.native.geometry(self.app.pid, self.scale))["elements"] else None),
            "Native Retty pane was not found", 20)
        actual = Path(self.geometry_data["executable"]).resolve()
        if actual != self.runner.executable:
            raise Failure("Running process is not the requested bundle executable")
        actual_scale = self.geometry_data["scale"]
        if self.scale is not None and abs(actual_scale - self.scale) > 0.01:
            raise Skipped("Window did not adopt the requested backing scale")
        wait_for(lambda: list(self.control.glob("ready-*.json")), "Controlled shell did not render")
        return actual_scale

    def sessions(self):
        return request(self.socket_path, "list")["sessions"]

    def first_pid(self):
        sessions = self.sessions()
        ready = {int(path.stem.split("-")[1]) for path in self.control.glob("ready-*.json")}
        matches = [session for session in sessions if session.get("pid") in ready]
        if not matches:
            raise Failure("No daemon session belongs to the controlled shell")
        return matches[0]["pid"]

    def refresh(self):
        self.geometry_data = self.native.geometry(self.app.pid)
        return self.geometry_data

    def point(self, pid, row, col, pane="pane-primary"):
        self.refresh()
        rect = self.geometry_data["elements"][pane]
        session = next(item for item in self.sessions() if item.get("pid") == pid)
        cols = session["size"]["cols"]
        cell_width = rect["width"] / cols
        line_height = 14.0 * 1.56
        return (rect["x"] + (col + 0.5) * cell_width,
                rect["y"] + (row + 0.5) * line_height)

    def ready_layout(self, pid):
        return json.loads((self.control / f"ready-{pid}.json").read_text())["layout"]

    def command(self, pid, sequence=b"", action="capture"):
        self.command_id += 1
        number = self.command_id
        path = self.control / f"command-{number}.json"
        temporary = path.with_suffix(".tmp")
        temporary.write_text(json.dumps({"pid": pid, "action": action,
                                         "sequence": sequence.hex()}), encoding="utf-8")
        temporary.replace(path)
        wait_for(lambda: (self.control / f"armed-{number}-{pid}.json").exists(),
                 "Controlled shell did not arm input")
        return number

    def result(self, number, pid, seconds=6):
        path = self.control / f"result-{number}-{pid}.json"
        wait_for(path.exists, "Controlled shell did not receive native input", seconds)
        return bytes.fromhex(json.loads(path.read_text())["hex"])

    def cleanup(self):
        errors = []
        session_pids = []
        try:
            if self.socket_path.is_socket():
                session_pids = [item["pid"] for item in self.sessions() if item.get("pid")]
        except Exception:
            pass
        if self.app is not None and self.app.poll() is None:
            self.app.terminate()
            try:
                self.app.wait(timeout=6)
            except subprocess.TimeoutExpired:
                self.app.kill()
                self.app.wait(timeout=3)
        try:
            if self.socket_path.is_socket():
                request(self.socket_path, "shutdown", force=True)
        except Exception:
            errors.append("Private daemon shutdown failed")
        if self.old is not None and self.old.poll() is None:
            self.old.terminate()
            try:
                self.old.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.old.kill()
                self.old.wait()
        try:
            if self.native is not None:
                self.native.clear_pasteboard(self.board)
        except Exception:
            errors.append("Isolated pasteboard cleanup failed")
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline and self.socket_path.exists():
            time.sleep(0.05)
        if self.socket_path.exists():
            errors.append("Private daemon socket was not removed")
        for pid in session_pids:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                continue
            except PermissionError:
                errors.append("Controlled shell could not be reaped")
                continue
            if not (self.control / f"exited-{pid}.json").exists():
                errors.append("Controlled shell did not exit")
        # Keep the directory on failure only long enough for this method to
        # finish; normal macOS temp-file reclamation handles an unreaped child.
        try:
            import shutil
            shutil.rmtree(self.root)
        except OSError:
            errors.append("Private temporary directory cleanup failed")
        return errors


class Runner:
    def __init__(self, args):
        self.args = args
        self.app = args.app.resolve(strict=True)
        self.executable = (self.app / "Contents/MacOS/retty").resolve(strict=True)
        self.daemon = (self.app / "Contents/MacOS/retty-daemon").resolve(strict=True)
        if self.executable.parent != self.app / "Contents/MacOS":
            raise Failure("Bundle executable escapes the selected app")
        self.report = Report(self.app)
        self.report.secrets.append(str(args.old_daemon.resolve(strict=False)) if args.old_daemon else "")
        self.receiver = Receiver()
        self.base_root = Path(tempfile.mkdtemp(prefix="retty-macos-tools-", dir="/tmp"))
        self.report.add_root(self.base_root)
        self.native = None
        self.daemon_build = None
        self.daemon_pid = None

    def isolated_env(self, home, runtime, config):
        # Do not inherit account tokens, SSH configuration, sockets, user shell,
        # DYLD state, or application overrides into the test process.
        path = "/usr/bin:/bin:/usr/sbin:/sbin"
        return {
            "HOME": str(home),
            "LOGNAME": "retty-test",
            "USER": "retty-test",
            "SHELL": "/bin/zsh",
            "PATH": path,
            "LANG": "en_US.UTF-8",
            "LC_ALL": "en_US.UTF-8",
            "TMPDIR": str(home),
            "XDG_RUNTIME_DIR": str(runtime),
            "RETTY_CONFIG_DIR": str(config),
            "RETTY_TEST_CONTROL": str(home),
            "__CF_USER_TEXT_ENCODING": f"{os.getuid()}:0:0",
        }

    def verify_bundle(self):
        subprocess.run(["codesign", "--verify", "--deep", "--strict", str(self.app)],
                       check=True, capture_output=True, timeout=30)
        with (self.app / "Contents/Info.plist").open("rb") as stream:
            plist = plistlib.load(stream)
        if plist.get("CFBundleExecutable") != "retty" or not plist.get("NSHighResolutionCapable"):
            raise Failure("Bundle metadata is missing the native executable or Retina support")
        env = self.isolated_env(self.base_root, self.base_root, self.base_root)
        client = subprocess.check_output([str(self.executable), "--version"], env=env,
                                         text=True, timeout=10).splitlines()
        daemon = subprocess.check_output([str(self.daemon), "--version"], env=env,
                                         text=True, timeout=10).strip()
        if len(client) != 2 or not client[0].startswith("retty ") or client[1] != f"daemon {daemon}":
            raise Failure("Bundle client/daemon build fingerprints do not match")
        self.daemon_build = daemon
        architecture = subprocess.check_output(["lipo", "-archs", str(self.executable)],
                                               text=True, timeout=10).strip()
        architectures = architecture.split()
        if platform.machine() in architectures:
            self.test_architecture = platform.machine()
        elif len(architectures) == 1:
            self.test_architecture = architectures[0]
        else:
            raise Failure("Bundle has no executable architecture matching this native test process")
        self.report.metadata = {
            "macos": platform.mac_ver()[0],
            "host_architecture": platform.machine(),
            "executable_architectures": architectures,
            "test_architecture": self.test_architecture,
            "client_version": client[0].removeprefix("retty "),
            "daemon_build": daemon,
            "bundle_id": plist.get("CFBundleIdentifier"),
            "url_mode": "open" if self.args.allow_browser else "observe",
            "native_driver": "CoreGraphics HID events + AppKit accessibility geometry",
            "url_observer": "in-process NSWorkspace openURL: observer",
        }

    def prepare(self):
        self.verify_bundle()
        env = self.isolated_env(self.base_root, self.base_root, self.base_root)
        self.native = Native(self.args.report_dir.resolve() / "tools", env, self.test_architecture)
        self.report.add_root(self.args.report_dir.resolve())
        permissions = self.native.permissions()
        if not permissions["accessibility"]:
            raise Skipped("Accessibility permission is unavailable for the fixed-path native driver; grant it, then rerun")
        if not permissions["post_events"]:
            raise Skipped("Input Monitoring/post-event permission is unavailable; grant it, then rerun")

    def run_scenario(self, scenario, scale, old_daemon=None):
        session = AppSession(self, scenario, scale, old_daemon)
        selected = self.args.cases
        try:
            actual_scale = session.start()
            pid = session.first_pid()
            startup = {"daemon_build": self.daemon_build, "executable_verified": True}
            if session.old_build is not None:
                startup["previous_daemon_build"] = session.old_build
                startup["upgrade_verified"] = True
            self.report.case(scenario, "startup", actual_scale, "passed", **startup)
            if "links" in selected:
                self.report.run(scenario, "links-and-selection", actual_scale,
                                lambda: self.native.events, lambda: self.links(session, pid))
            if "keyboard" in selected:
                self.report.run(scenario, "terminal-key-corpus", actual_scale,
                                lambda: self.native.events, lambda: self.keyboard(session, pid))
            if "paste" in selected:
                self.report.run(scenario, "private-clipboard-paste", actual_scale,
                                lambda: self.native.events, lambda: self.paste(session, pid))
            if "split" in self.args.cases:
                self.report.run(scenario, "split-focus", actual_scale,
                                lambda: self.native.events, lambda: self.split(session, pid))
            if "links" in selected and not self.args.allow_browser:
                self.report.case(scenario, "loopback-receiver", actual_scale, "skipped",
                                 reason="Browser opening is suppressed; use --allow-browser for actual-open coverage")
        except Skipped as error:
            self.report.case(scenario, "startup", scale, "skipped", reason=str(error))
        except Exception as error:
            self.report.case(scenario, "startup", scale, "failed",
                             reason=self.report.redact(error) or error.__class__.__name__)
        finally:
            errors = session.cleanup()
            self.report.case(scenario, "cleanup", scale, "failed" if errors else "passed",
                             reason="; ".join(errors) if errors else "private resources reclaimed")
            self.daemon_pid = None

    def links(self, session, pid):
        layout = session.ready_layout(pid)
        native_before = self.native.events
        for item in layout["links"]:
            for modifiers in ("none", "cmd"):
                before = spy_urls(session.spy_log)
                received_before = len(self.receiver.requests)
                session.native.click(session.app.pid, session.point(pid, item["row"], item["col"]), modifiers)
                wait_for(lambda: len(spy_urls(session.spy_log)) == len(before) + 1,
                         "Native link click did not reach NSWorkspace exactly once")
                observed = spy_urls(session.spy_log)
                if observed != before + [item["url"]]:
                    raise Failure("Observed link is incomplete, duplicated, or from the wrong segment")
                if self.args.allow_browser:
                    wait_for(lambda: len(self.receiver.requests) > received_before,
                             "System URL open did not reach the loopback receiver")
                    expected = receiver_path(item["url"])
                    if self.receiver.requests[received_before:] != [expected]:
                        raise Failure("Loopback receiver got a duplicate or incomplete request")
                time.sleep(0.18)
                if len(spy_urls(session.spy_log)) != len(before) + 1:
                    raise Failure("One native click produced multiple system opens")
                if self.args.allow_browser and len(self.receiver.requests) != received_before + 1:
                    raise Failure("One native click produced multiple HTTP requests")
        before = spy_urls(session.spy_log)
        received_before = len(self.receiver.requests)
        first = layout["links"][0]
        start = session.point(pid, first["row"], first["col"])
        end = session.point(pid, first["row"], first["col"] + 2)
        session.native.drag(session.app.pid, start, end)
        # A press moved completely away from the link is the native cancel path.
        cancelled_end = session.point(pid, layout["background"]["row"], layout["background"]["col"])
        session.native.drag(session.app.pid, start, cancelled_end)
        session.native.drag(session.app.pid, start, end, "shift")
        session.native.click(session.app.pid, start, "shift")
        background = layout["background"]
        session.native.click(session.app.pid, session.point(pid, background["row"], background["col"]))
        time.sleep(0.35)
        if spy_urls(session.spy_log) != before or len(self.receiver.requests) != received_before:
            raise Failure("Drag, cancellation, Shift selection, or solid background opened a link")
        return {"link_targets": len(layout["links"]), "opens_per_target": 2,
                "system_calls": 2 * len(layout["links"]),
                "receiver_requests": len(self.receiver.requests) if self.args.allow_browser else 0,
                "selection_negative_checks": 5,
                "native_events_for_case": self.native.events - native_before}

    def keyboard(self, session, pid):
        for index, (sequence, name, expected) in enumerate(FIXTURE.KEY_CASES):
            number = session.command(pid, sequence, "key")
            key, modifiers = KEY_NAMES[name]
            session.native.key(session.app.pid, key, modifiers)
            actual = session.result(number, pid)
            if actual != expected:
                raise Failure(f"Native terminal key corpus mismatch at case {index + 1}")
        return {"key_cases": len(FIXTURE.KEY_CASES), "shift_enter": "verified as native key events"}

    def paste(self, session, pid):
        payload = session.control / "paste.txt"
        payload.write_text(FIXTURE.PASTE_TEXT, encoding="utf-8")
        number = session.command(pid)
        session.native.paste(session.app.pid, session.board, payload)
        time.sleep(0.25)
        if (session.control / f"result-{number}-{pid}.json").exists():
            raise Failure("Multiline paste reached the PTY before confirmation")
        session.native.key(session.app.pid, "return", "cmd")
        actual = session.result(number, pid)
        if actual != FIXTURE.PASTE_TEXT.replace("\n", "\r").encode():
            raise Failure("Confirmed paste bytes differ from the controlled fixture")
        payload.write_text("RETTY_NATIVE_CANCELLED\n", encoding="utf-8")
        number = session.command(pid)
        session.native.paste(session.app.pid, session.board, payload)
        time.sleep(0.15)
        session.native.key(session.app.pid, "escape")
        time.sleep(0.25)
        if (session.control / f"result-{number}-{pid}.json").exists():
            raise Failure("Cancelled multiline paste reached the PTY")
        return {"confirm": True, "cancel": True, "clipboard": "unique named pasteboard; general pasteboard untouched"}

    def split(self, session, pid):
        before = len(session.sessions())
        session.native.key(session.app.pid, "d", "cmd")
        geometry = wait_for(lambda: (value if "add-pick" in (value := session.refresh())["elements"] else None),
                            "Native split picker did not appear")
        add = geometry["elements"]["add-pick"]
        session.native.click(session.app.pid, (add["x"] + add["width"] / 2,
                                                add["y"] + add["height"] / 2))
        session.native.key(session.app.pid, "return")
        wait_for(lambda: len(session.sessions()) == before + 1, "Split did not create exactly one shell")
        wait_for(lambda: "pane-secondary" in session.refresh()["elements"], "Secondary native pane was not drawn")
        ready = {int(path.stem.split("-")[1]) for path in session.control.glob("ready-*.json")}
        other = next(item["pid"] for item in session.sessions() if item.get("pid") in ready and item["pid"] != pid)
        number = session.command(pid)
        session.native.key(session.app.pid, "a")
        if session.result(number, pid) != b"a":
            raise Failure("Primary pane did not receive its focused native key")
        background = session.ready_layout(other)["background"]
        session.native.click(session.app.pid, session.point(other, background["row"], background["col"], "pane-secondary"))
        number = session.command(other)
        session.native.key(session.app.pid, "b")
        if session.result(number, other) != b"b":
            raise Failure("Secondary pane did not receive focus and native key")
        return {"sessions": before + 1, "focus_routing": "two native key deliveries verified"}


def self_test():
    fixture = FIXTURE
    terminal = runpy.run_path(str(HERE / "test-terminal.py"))
    source = terminal["cases"]
    assert len(source) == len(fixture.KEY_CASES)
    assert fixture.KEY_CASES[0][1] == "shift-return"
    assert all(name in KEY_NAMES for _, name, _ in fixture.KEY_CASES)
    for (sequence, _, expected), (actual_sequence, _, actual_expected) in zip(source, fixture.KEY_CASES):
        assert sequence == actual_sequence and expected == actual_expected
    for port in (1024, 65535):
        data = fixture.screen_bytes(port)
        assert data.count(b"\x1b]8;;") == 8
        assert data.count(b"\x1b[48;2;32;64;96m") == 3
        for item in fixture.layout(port)["links"]:
            assert receiver_path(item["url"]).startswith("/")
            assert urlsplit(item["url"]).fragment
    with tempfile.TemporaryDirectory(prefix="retty-macos-selftest-") as directory:
        path = Path(directory) / "spy.bin"
        urls = fixture.layout(43210)["links"]
        with path.open("wb") as stream:
            for item in urls:
                encoded = item["url"].encode()
                stream.write(struct.pack("!I", len(encoded)) + encoded)
        assert spy_urls(path) == [item["url"] for item in urls]
        path.write_bytes(b"\0\0\0\x20short")
        try:
            spy_urls(path)
        except Failure:
            pass
        else:
            raise AssertionError("truncated spy record was accepted")
        report = Report(Path("/private/Retty.app"))
        report.secrets.append(directory)
        redacted = report.redact(f"{directory}/input http://127.0.0.1:1/private")
        assert directory not in redacted and "http://" not in redacted
    print("PASS portable macOS fixtures, key corpus, spy decoding, loopback-only URLs, redaction")
    return 0


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, default=ROOT / "target/release/Retty.app")
    parser.add_argument("--report-dir", type=Path, default=ROOT / "target/macos-native")
    parser.add_argument("--scale", choices=("auto", "1", "2", "all"), default="auto")
    parser.add_argument("--scenario", choices=("new", "old", "all"), default="new")
    parser.add_argument("--old-daemon", type=Path, help="Different-version retty-daemon for the isolated upgrade scenario")
    parser.add_argument("--case", dest="cases", action="append",
                        choices=("links", "keyboard", "paste", "split"),
                        help="Run only this automated case (repeatable; default: all)")
    parser.add_argument("--allow-browser", action="store_true",
                        help="Allow the user's default browser to open only the local test pages")
    parser.add_argument("--self-test", action="store_true", help="Run portable fixture tests on any host")
    return parser.parse_args()


def main():
    args = parse_args()
    if args.self_test:
        return self_test()
    if platform.system() != "Darwin":
        print("SKIP native macOS suite: a logged-in macOS graphical session is required; no native case passed")
        return 4
    if args.scenario in ("old", "all") and args.old_daemon is None:
        print("SKIP old-daemon scenario: --old-daemon must name a different-version executable")
        return 4
    args.cases = args.cases or ["links", "keyboard", "paste", "split"]
    runner = None
    try:
        runner = Runner(args)
        runner.prepare()
        scales = [1, 2] if args.scale == "all" else [None if args.scale == "auto" else int(args.scale)]
        scenarios = ["new", "old"] if args.scenario == "all" else [args.scenario]
        for scenario in scenarios:
            for scale in scales:
                old = args.old_daemon.resolve(strict=True) if scenario == "old" else None
                runner.run_scenario(scenario, scale, old)
        return runner.report.write(args.report_dir)
    except Skipped as error:
        print(f"SKIP native macOS suite: {error}; no native case passed")
        if runner is not None:
            runner.report.case("setup", "native-permissions", None, "skipped", reason=str(error))
            runner.report.write(args.report_dir)
        return 4
    except Exception as error:
        if runner is not None:
            runner.report.case("setup", "bundle-or-native-driver", None, "failed",
                               reason=runner.report.redact(error) or error.__class__.__name__)
            runner.report.write(args.report_dir)
        else:
            print("FAIL native macOS setup; no native case passed")
        return 3
    finally:
        if runner is not None:
            runner.receiver.close()
            import shutil
            shutil.rmtree(runner.base_root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
