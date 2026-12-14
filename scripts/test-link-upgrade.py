#!/usr/bin/env python3
"""Open five synthetic OSC 8 targets after a real daemon upgrade on Linux.

Set RETTY_TEST_DAEMON_PREVIOUS to a protocol 7 (or later) older daemon.
Run against bundled binaries, or set RETTY_TEST_BUILD_DIR to target/debug.
No network or actual browser is used.
"""
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
desktop = runpy.run_path(str(ROOT / "scripts/test-desktop.py"))
request, wait = desktop["request"], desktop["wait_for"]


def run(root):
    old = Path(os.environ["RETTY_TEST_DAEMON_PREVIOUS"]).resolve()
    build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", ROOT / "target/release")).resolve()
    config = root / "cfg"
    config.mkdir()
    (config / "config.json").write_text(json.dumps({
        "persist_sessions": True, "show_tray": False, "reduce_motion": True,
    }))
    sock = root / "retty/daemon.sock"
    sock.parent.mkdir(mode=0o700)
    env = dict(HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_SESSION_TYPE="x11",
               RETTY_CONFIG_DIR=str(config), SHELL="/bin/sh", LANG="C.UTF-8",
               DISPLAY=os.environ["DISPLAY"], XAUTHORITY=os.environ["XAUTHORITY"],
               PATH=f"{root}:/usr/bin:/bin")
    browser = root / "xdg-open"
    browser.write_text('#!/bin/sh\nprintf "%s\\n" "$1" >> "$HOME/opened"\n')
    browser.chmod(0o700)
    url = "https://example.invalid/login?state=".ljust(438, "x")
    def link(text):
        return f"\033]8;;{url}\007{text}\033]8;;\007"
    lines = [link(url[i:i+111]) for i in range(0, len(url), 111)]
    lines += [link("Click here to authenticate")]
    (root / "display").write_text("\033[2J\033[4;1H" + "\r\n".join(lines))
    daemon = subprocess.Popen([old, "--socket", sock], cwd=root, env=env)
    app = ui = None
    try:
        wait(sock.exists, "old daemon")
        old_version = request(sock, "hello")["hello"]
        request(sock, "create", cwd=str(root), shell="/bin/sh",
                size={"rows": 32, "cols": 124}, args=[])
        def sessions():
            return request(sock, "list")["sessions"]
        original, = sessions()
        app = subprocess.Popen([build / "retty"], cwd=root, env=env)
        ui = desktop["Desktop"]()
        def upgraded():
            try:
                return request(sock, "hello")["hello"] != old_version and sessions()
            except (OSError, EOFError):
                return False
        restored, = wait(upgraded, "upgrade preserving one shell")
        assert (original["pid"], original["id"]) == (restored["pid"], restored["id"])
        ui.keys("Control_L", "Shift_L", "t")
        fresh, = wait(lambda: [s for s in sessions() if s["id"] != original["id"]],
                      "explicitly created new tab")
        assert fresh["size"]["cols"] > 111
        request(sock, "input", id=fresh["id"],
                bytes=list(b"stty -onlcr; cat display; sleep 60\r"))
        def spans():
            return request(sock, "snapshot", id=fresh["id"], offset=0)["frame"].get("links")
        links = wait(spans, "OSC 8 metadata")
        assert [item["row"] for item in links] == list(range(3, 8))
        assert all(item["url"] == url for item in links)
        time.sleep(0.25)
        opened = root / "opened"
        for index, item in enumerate(links):
            # Fixed 1x desktop, 14 pt terminal grid. Click inside each label.
            ui.click(288, 68 + round(21.7 * item["row"]))
            wait(lambda: opened.exists() and len(opened.read_text().splitlines()) > index,
                 "browser dispatch")
        assert opened.read_text().splitlines() == [url] * 5
        request(sock, "close", id=original["id"])
        wait(lambda: len(list(sock.parent.glob("daemon.sock.?"))) == 1, "old PTY cleanup")
        remaining, = sessions()
        assert remaining["pid"] == fresh["pid"]
        print("PASS preserved old PID, opened 5 complete targets and retired old PTY")
    finally:
        if ui:
            ui.close()
        if app:
            app.terminate()
            app.wait(timeout=5)
        if sock.exists():
            request(sock, "shutdown", force=True)
        daemon.wait(timeout=5)


if __name__ == "__main__":
    subprocess.run(["xvfb-run", "-a", "-s", "-screen 0 1280x800x24",
                    sys.executable, "-c",
                    "import runpy,sys;runpy.run_path(sys.argv[1],run_name='__xvfb__')",
                    str(Path(__file__).resolve())], check=True)
elif __name__ == "__xvfb__":
    with tempfile.TemporaryDirectory(prefix="retty-upgrade-", dir="/tmp") as folder:
        run(Path(folder))
