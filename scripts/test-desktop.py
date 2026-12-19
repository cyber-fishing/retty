#!/usr/bin/env python3
"""Smoke test for a real Linux Rune window. Always send input to a private Xvfb."""
import base64
import ctypes as c
import json
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time


def wait_for(predicate, label, seconds=12):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if value := predicate():
            return value
        time.sleep(0.05)
    raise TimeoutError(label)


class Desktop:
    def __init__(self):
        self.x = c.CDLL("libX11.so.6")
        self.test = c.CDLL("libXtst.so.6")
        self.x.XOpenDisplay.restype = c.c_void_p
        self.display = c.c_void_p(self.x.XOpenDisplay(None))
        assert self.display
        window = wait_for(self.window, "Retty window")
        self.x.XSetInputFocus(self.display, window, 1, 0)
        self.x.XFlush(self.display)
        time.sleep(0.7)

    @staticmethod
    def window():
        windows = subprocess.check_output(["xwininfo", "-root", "-tree"], text=True)
        for line in windows.splitlines():
            if '"Retty"' in line:
                # The title is set before X11 maps the window. Focusing an
                # unmapped window fails with BadMatch on slower desktops.
                window = line.split()[0]
                info = subprocess.run(
                    ["xwininfo", "-id", window], text=True, capture_output=True,
                    env={**os.environ, "LC_ALL": "C"},
                )
                if info.returncode == 0 and "Map State: IsViewable" in info.stdout:
                    return int(window, 16)

    def clipboard_ready(self):
        atom = self.x.XInternAtom(self.display, b"CLIPBOARD", 0)
        return bool(self.x.XGetSelectionOwner(self.display, atom))

    def keys(self, *names):
        codes = []
        for name in names:
            sym = self.x.XStringToKeysym(name.encode())
            code = self.x.XKeysymToKeycode(self.display, sym)
            assert code, name
            codes.append(code)
        for code in codes:
            self.test.XTestFakeKeyEvent(self.display, code, 1, 0)
        for code in reversed(codes):
            self.test.XTestFakeKeyEvent(self.display, code, 0, 0)
        self.x.XFlush(self.display)
        time.sleep(0.08 if os.environ.get("CI") else 0.045)

    def click(self, x, y):
        self.test.XTestFakeMotionEvent(self.display, 0, x, y, 0)
        for down in (1, 0):
            self.test.XTestFakeButtonEvent(self.display, 1, down, 0)
        self.x.XFlush(self.display)
        time.sleep(0.35 if os.environ.get("CI") else 0.2)

    def type_text(self, value):
        for key in value:
            self.keys("space" if key == " " else key)

    def close(self):
        self.x.XCloseDisplay(self.display)

    def capture(self, name):
        time.sleep(0.55)
        if directory := os.environ.get("RETTY_TEST_SCREENSHOTS"):
            from PIL import ImageGrab
            path = Path(directory)
            path.mkdir(parents=True, exist_ok=True)
            ImageGrab.grab(xdisplay=os.environ["DISPLAY"]).save(path / f"native-{name}.png")


def request(path, op, **kwargs):
    payload = json.dumps({"op": op, **kwargs}).encode()
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(4)
        sock.connect(str(path))
        sock.sendall(struct.pack("!BI", 1, len(payload)) + payload)
        with sock.makefile("rb") as stream:
            version, size = struct.unpack("!BI", stream.read(5))
            assert version == 1 and size <= 16 * 1024 * 1024
            reply = json.loads(stream.read(size))
            assert "error" not in reply, reply
            return reply


def prepare_ssh(tmp, env):
    """Use only the isolated sshd created by test-ssh.sh, never ~/.ssh."""
    if not os.environ.get("RETTY_TEST_SSH_HOME"):
        return None
    home = Path(os.environ["RETTY_TEST_SSH_HOME"]).resolve()
    ssh_config = Path(os.environ["RETTY_TEST_SSH_CONFIG"]).resolve()
    if (home.parent.parent != Path("/tmp") or not home.parent.name.startswith("retty-test.")
            or home.name != "home" or ssh_config != home.parent / "client"):
        raise ValueError("Expected the isolated SSH test fixture")
    wrapper = tmp / "bin"
    wrapper.mkdir()
    ssh = wrapper / "ssh"
    ssh.write_text('#!/bin/sh\nexec /usr/bin/ssh -F "$RETTY_TEST_SSH_CONFIG" "$@"\n')
    ssh.chmod(0o700)
    env["PATH"] = f"{wrapper}:{env['PATH']}"
    env.pop("RETTY_DAEMON_DIR", None)
    # Exercise actual Include discovery. Only this one literal alias should be
    # importable. The wildcard must never become a connection destination.
    conf = tmp / ".ssh"
    conf.mkdir(mode=0o700)
    (conf / "config").write_text(f'Include "{ssh_config}"\nHost * !blocked\n')
    return home


def remote_delivery(ui, home, config, env):
    import shlex

    path = home / ".retty" / "remote" / "daemon.sock"
    def workspace():
        return json.loads((config / "config.json").read_text())

    assert not path.exists()
    ui.keys("Control_L", "comma")
    time.sleep(0.35)
    ui.click(708, 166)  # Servers
    ui.click(507, 215)  # Import SSH config
    ui.capture("import")
    ui.click(836, 644)
    wait_for(lambda: len(workspace()["machines"]) == 2, "import selected SSH alias")
    settings = workspace()
    remote = next(m for m in settings["machines"] if m.get("host") == "retty-test")
    assert remote["remote_daemon"]
    assert not any(p["machine_id"] == remote["id"] for p in settings["pages"])
    assert not path.exists(), "import must not trigger installation"
    ui.capture("imported")
    ui.keys("Escape")
    ui.capture("inactive-server")
    ui.click(189, 179)  # + opens saved destinations, without adding a server
    time.sleep(0.3)
    ui.type_text("retty test")
    ui.capture("switch-server")
    assert not path.exists(), "search must not start SSH"
    ui.keys("Return")
    wait_for(lambda: workspace()["active_page_id"] != settings["active_page_id"], "connect machine")
    wait_for(path.is_socket, "deploy packaged daemon")
    sessions = wait_for(lambda: request(path, "list")["sessions"], "remote shell")
    assert len(sessions) == 1
    session = sessions[0]["id"]
    assert Path(sessions[0]["initial_cwd"]) == home
    ui.capture("remote-login")

    def output():
        return "\n".join(request(path, "history", id=session, range=None)["lines"])

    ui.type_text("echo remote42")
    ui.keys("Return")
    wait_for(lambda: any(s.strip() == "remote42" for s in output().splitlines()), "remote input")

    files = {
        "评测报告 07.md": "# Run 07\n\n评测完成。\n".encode(),
        "result.csv": b"model,score\nbaseline,0.78\ntrial,0.85\n",
        "features.bin": bytes(range(255, -1, -1)) * 16391,
    }
    for name, data in files.items():
        (home / name).write_bytes(data)
    command = 'cd "$HOME" && .retty/remote/daemon send --json -- ' + shlex.join(files)
    sent = json.loads(subprocess.check_output(
        ["ssh", "-oBatchMode=yes", "retty-test", command], env=env, timeout=15))
    assert len(sent) == len(files)
    for item in sent:
        receipt = config / "inbox" / item["id"] / "receipt.json"
        wait_for(receipt.is_file, "desktop receives remote file")
        wait_for(lambda: json.loads(receipt.read_text())["received_at"], "committed receipt")
        assert json.loads(receipt.read_text())["machine"] == remote["name"]
        local = receipt.parent / "files" / item["name"]
        assert local.read_bytes() == files[item["name"]]
        assert (home / item["name"]).read_bytes() == local.read_bytes()
    wait_for(lambda: not request(path, "outbox", watch=False)["files"], "remote receipt ACK")
    assert len(list((config / "inbox").glob("*/files/features.bin"))) == 2
    ui.keys("Control_L", "Shift_L", "i")
    ui.capture("remote-inbox")
    ui.keys("Control_L", "Shift_L", "f")
    for name in "result":
        ui.keys(name)
    ui.capture("remote-find")
    result = next(item for item in sent if item["name"] == "result.csv")
    marker = config / "inbox" / result["id"] / "read"
    assert not marker.exists(), "searching must not open the file"
    ui.click(1198, 761)  # Mark read without launching a desktop application
    wait_for(marker.exists, "mark received files read")
    ui.capture("remote-read")
    ui.click(1238, 41)  # Close inbox, not the underlying session.
    if os.environ.get("RETTY_TEST_SLOW_LINK") == "1":
        # Under a reproducible bandwidth cap there is enough time to
        # exercise the progress row using real pointer clicks.
        payload = bytes(range(256)) * 65536
        name = "checkpoint-08.bin"
        (home / name).write_bytes(payload)
        command = 'cd "$HOME" && .retty/remote/daemon send --json -- ' + name
        queued = json.loads(subprocess.check_output(
            ["ssh", "-oBatchMode=yes", "retty-test", command], env=env, timeout=20))[0]
        folder = config / "inbox" / queued["id"]
        part = folder / "partial"
        marker = folder / "paused"
        local = folder / "files" / name
        wait_for(lambda: part.exists() and part.stat().st_size > 524288, "partial download")
        ui.keys("Control_L", "Shift_L", "i")
        ui.capture("receiving")
        ui.click(1186, 89)  # Pending only
        ui.capture("pending")
        ui.click(1211, 157)  # Pause
        wait_for(marker.exists, "pause marker")
        ui.capture("paused")
        before = part.stat()
        assert before.st_size > 0 and not local.exists()
        assert request(path, "outbox", watch=False)["files"] == [queued]
        time.sleep(0.35)
        assert part.stat().st_size == before.st_size
        ui.click(1211, 157)  # Continue
        wait_for(local.is_file, "resume", seconds=24)
        assert local.stat().st_ino == before.st_ino and local.read_bytes() == payload
        wait_for(lambda: not request(path, "outbox", watch=False)["files"], "final ACK")
        assert not marker.exists()
        ui.keys("Escape")
        print("PASS  native pause, continued on same inode and verified 16 MiB")
    ui.keys("Control_L", "Shift_L", "w")
    wait_for(lambda: not request(path, "list")["sessions"], "close remote shell")
    print("PASS  native SSH import, deployment, input, external CLI, verified files, repeated name, search, read state, close")


def run(tmp):
    build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", "target/release")).resolve()
    desktop = build / "retty"
    runtime = tmp / "run"
    runtime.mkdir(mode=0o700)
    config = tmp / "config"
    path = runtime / "retty" / "daemon.sock"
    env = dict(os.environ, HOME=str(tmp), SHELL="/bin/sh", XDG_RUNTIME_DIR=str(runtime),
               LANGUAGE="en_US",
               RETTY_CONFIG_DIR=str(config), PATH=f"{build}:{os.environ['PATH']}")
    for name in ("RETTY_NO_DAEMON", "RETTY_SOCKET", "RETTY_CLI", "WAYLAND_DISPLAY",
                 "XDG_CONFIG_HOME", "DBUS_SESSION_BUS_ADDRESS"):
        env.pop(name, None)

    home = prepare_ssh(tmp, env)
    server = subprocess.Popen([
        os.environ.get("RETTY_TEST_LOCAL_DAEMON", build / "retty-daemon"),
        "--socket", path,
    ], env=env, cwd=tmp)
    app = None
    try:
        wait_for(path.is_socket, "daemon startup")
        app = subprocess.Popen([desktop], env=env, cwd=tmp)
        ui = Desktop()

        def sessions():
            return request(path, "list")["sessions"]

        first = wait_for(sessions, "first shell")[0]["id"]

        def output():
            return "\n".join(request(path, "history", id=first, range=None)["lines"])

        ui.type_text("echo native42")
        ui.keys("Return")
        wait_for(lambda: any(s.strip() == "native42" for s in output().splitlines()), "typed text")
        command = base64.b64encode(b"echo PASTE_$((7*7))\n").decode()
        osc52 = f"printf '\\033]52;c;{command}\\007'\r"
        request(path, "input", id=first, bytes=list(osc52.encode()))
        wait_for(ui.clipboard_ready, "OSC 52 clipboard ownership")
        rows = sessions()[0]["size"]["rows"]
        ui.keys("Control_L", "Shift_L", "v")
        # The prompt floats above the existing grid even with a cold renderer.
        ui.capture("paste")
        assert sessions()[0]["size"]["rows"] == rows
        assert "PASTE_49" not in output()
        ui.keys("Control_L", "Return")
        wait_for(lambda: "PASTE_49" in output(), "confirmed paste")
        wait_for(lambda: sessions()[0]["size"]["rows"] == rows, "restored terminal height")
        if shutil.which("xclip"):
            image = (Path(__file__).resolve().parent.parent / "assets/tray-36.png").read_bytes()
            subprocess.run(["xclip", "-selection", "clipboard", "-t", "image/png", "-i"],
                           input=image, check=True, env=env)
            wait_for(ui.clipboard_ready, "image clipboard ownership")
            ui.keys("Control_L", "Shift_L", "v")
            wait_for(lambda: "clipboard.png" in output(), "paste image as local cache path")
            cached = next(tmp.glob(".retty/cache/*/clipboard.png"))
            assert cached.read_bytes() == image and str(cached) in output()
            ui.capture("clipboard-image")
            ui.keys("Control_L", "c")
        ui.keys("Control_L", "Shift_L", "k")
        ui.capture("overview")
        assert len(sessions()) == 1
        ui.keys("Escape")
        time.sleep(0.3)
        ui.keys("Control_L", "Shift_L", "d")
        ui.capture("split-picker")
        assert len(sessions()) == 1, "opening the picker must not create a shell"
        ui.click(465, 494)  # Stage one additional terminal
        ui.capture("split-proposal")
        assert len(sessions()) == 1
        ui.keys("Return")
        wait_for(lambda: len(sessions()) == 2, "split shell")
        ui.capture("split")
        split_rows = sessions()[0]["size"]["rows"]
        original_ids = {s["id"] for s in sessions()}

        def preferences():
            return json.loads((config / "config.json").read_text())

        original = preferences()
        ui.keys("Control_L", "comma")
        ui.capture("settings")
        ui.click(883, 592)
        ui.click(848, 655)  # 简体中文
        ui.click(631, 280)  # Light
        ui.click(811, 367)  # Teal
        ui.capture("appearance-preview")
        ui.keys("Escape")
        ui.capture("appearance-cancel")
        assert preferences()["appearance"] == original["appearance"]

        # Exercise actual text input, popup focus and Enter handling before changing
        # language. Nothing typed into the picker may reach either remote PTY.
        ui.keys("Control_L", "comma")
        time.sleep(0.35)
        ui.click(883, 592)
        ui.click(848, 685)  # English
        ui.click(734, 418)
        time.sleep(0.2)
        ui.type_text("system mono")
        time.sleep(0.15)
        ui.keys("Return")
        time.sleep(0.25)
        ui.click(881, 418)
        ui.keys("Control_L", "a")
        time.sleep(0.1)
        ui.type_text("18")
        time.sleep(0.15)
        ui.click(883, 592)
        ui.click(848, 655)
        time.sleep(0.5 if os.environ.get("CI") else 0.2)
        ui.click(635, 280)
        ui.click(811, 367)
        ui.capture("appearance-edited")
        ui.click(898, 683)  # Save
        wait_for(lambda: preferences()["font_size"] == 18, "save font size")
        saved = preferences()["appearance"]
        assert saved["language"] == "zh-CN" and saved["theme"] == "light", saved
        assert saved["accent"] == "teal" and saved["fonts"]["terminal"] == "ui-monospace", saved
        wait_for(lambda: all(s["size"]["rows"] < split_rows for s in sessions()), "resize with font")
        assert {s["id"] for s in sessions()} == original_ids
        for session_id in original_ids:
            history = request(path, "history", id=session_id, range=None)["lines"]
            assert all("system mono" not in line for line in history)
        ui.close()
        app.terminate()
        app.wait(timeout=5)
        app = subprocess.Popen([desktop], env=env, cwd=tmp)
        ui = Desktop()
        ui.capture("appearance-reopened")
        assert {s["id"] for s in sessions()} == original_ids
        assert all(s["size"]["rows"] < split_rows for s in sessions())
        ui.keys("Control_L", "comma")
        ui.capture("appearance-restored")
        ui.click(393, 683)  # Reset only visual choices
        ui.click(883, 592)
        ui.click(848, 625)  # Follow system language
        ui.click(898, 683)
        wait_for(lambda: preferences()["appearance"] == original["appearance"], "reset appearance")
        assert preferences()["font_size"] == original["font_size"]
        wait_for(lambda: all(s["size"]["rows"] == split_rows for s in sessions()), "restore PTY rows")
        print("PASS  native language, theme, accent, font picker, cancel, save, restart, reset")
        ui.keys("Control_L", "Shift_L", "t")
        wait_for(lambda: len(sessions()) == 3, "third tab")
        ui.capture("tabs")

        files = {
            "实验报告 01.md": "# 实验结果\n\n运行正常。\n".encode(),
            "metrics.csv": b"step,loss\n1,0.25\n2,0.11\n",
            "features.bin": bytes(range(256)) * 4096,
        }
        for name, data in files.items():
            (tmp / name).write_bytes(data)
        sent = json.loads(subprocess.check_output(
            [desktop, "send", "--json", "--", *files], env=env, cwd=tmp))
        assert len(sent) == len(files)
        for item in sent:
            local = config / "inbox" / item["id"] / "files" / item["name"]
            wait_for(local.is_file, f"receive {item['name']}")
            assert local.read_bytes() == files[item["name"]]
        wait_for(lambda: not request(path, "outbox", watch=False)["files"], "receipt ACK")
        ui.keys("Control_L", "Shift_L", "i")
        ui.capture("inbox")
        ui.click(940, 762)
        ui.capture("send")
        ui.keys("Escape")
        time.sleep(0.3)
        if directory := os.environ.get("RETTY_TEST_SCREENSHOTS"):
            # Reuse the isolated window's own PNG as a local picture fixture.
            picture = (Path(directory) / "native-settings.png").resolve()
            photo = json.loads(subprocess.check_output(
                [desktop, "send", "--json", "--", picture], env=env, cwd=tmp))[0]
            receipt = config / "inbox" / photo["id"]
            wait_for((receipt / "files" / picture.name).is_file, "local image")
            # The published file may be visible before its directory and
            # receipt have been synced. Only confirmed rows are clickable.
            wait_for(lambda: not request(path, "outbox", watch=False)["files"],
                     "local image receipt ACK", seconds=30)
            ui.keys("Control_L", "Shift_L", "f")
            for name in "settings":
                ui.keys(name)
            ui.capture("image-find")
            assert not (receipt / "read").exists()
            ui.click(1198, 761)
            wait_for((receipt / "read").exists, "mark received PNG read")
            ui.capture("image-read")
            ui.click(1238, 41)
        else:
            ui.keys("Escape")
        ui.keys("Control_L", "Shift_L", "w")
        wait_for(lambda: len(sessions()) == 2, "focus restored")
        assert app.poll() is None
        print("PASS  native keyboard, clipboard, split, settings, tabs, CLI, inbox, close")
        if home:
            remote_delivery(ui, home, config, env)
    except Exception:
        if (config / "config.json").is_file():
            print("DEBUG config.json:", (config / "config.json").read_text(), file=sys.stderr)
        if app is not None and app.poll() is None and "ui" in locals():
            ui.capture("failure")
        raise
    finally:
        if home:
            remote = home / ".retty" / "remote" / "daemon.sock"
            if remote.is_socket():
                try:
                    request(remote, "shutdown", force=True)
                    wait_for(lambda: not remote.exists(), "remote shutdown")
                except OSError:
                    pass
        for process in (app, server):
            if process is not None and process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


if __name__ == "__main__":
    # No switch can accidentally direct test keystrokes into the user's display.
    subprocess.run([
        "xvfb-run", "-a", "-s", "-screen 0 1280x800x24",
        sys.executable, "-c",
        'import sys,runpy; runpy.run_path(sys.argv[1], run_name="__xvfb__")',
        __file__,
    ], check=True)
elif __name__ == "__xvfb__":
    with tempfile.TemporaryDirectory(prefix="retty-window-", dir="/tmp") as directory:
        run(Path(directory))
