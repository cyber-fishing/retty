#!/usr/bin/env python3
"""Verify the pixel boundaries of ANSI cell backgrounds in an isolated X11 window."""
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def check(scale, theme, managed):
    graphics = runpy.run_path(str(ROOT / "scripts/test-terminal-graphics.py"))
    harness = runpy.run_path(str(ROOT / "scripts/test-desktop.py"))
    build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", ROOT / "target/release"))
    with tempfile.TemporaryDirectory(prefix="retty-grid-") as folder:
        home = Path(folder)
        cfg = home / "cfg"
        cfg.mkdir()
        (cfg / "config.json").write_text(json.dumps({
            "appearance": {"theme": theme}, "reduce_motion": True,
            "persist_sessions": managed, "show_tray": False,
        }))
        sock = home / "retty/daemon.sock"
        # Hard newlines, trailing blanks and changes in foreground colour
        # must not break a solid rectangular block or leave a corner gap.
        green = "\033[48;2;0;255;0m"
        magenta = "\033[48;2;255;0;255m"
        lines = [green + " " * 10 + "\033[31m" + " " * 10 + magenta + " " * 12
                 + "\033[0m" for _ in range(3)]
        screen = "\033[?25l\033[2J\033[3;1H" + "\r\n".join(lines)
        shell = home / "probe"
        shell.write_text("#!/bin/sh\nstty -opost\nprintf '%s' '" + screen
                         + "'\nexec sleep 20\n")
        shell.chmod(0o700)
        env = {k: v for k, v in os.environ.items() if not k.startswith("RETTY_")
               and k not in ("WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "XDG_CONFIG_HOME")}
        env.update(HOME=folder, SHELL=str(shell), RETTY_CONFIG_DIR=str(cfg),
                   XDG_RUNTIME_DIR=folder, XDG_SESSION_TYPE="x11",
                   WINIT_X11_SCALE_FACTOR=str(scale))
        app = subprocess.Popen([str((build / "retty").resolve())], cwd=folder, env=env)
        ui = None
        try:
            ui = harness["Desktop"]()
            def blocks():
                image = graphics["capture"](ui)
                pair = [graphics["color_rectangle"](image, c) for c in ("green", "magenta")]
                if all(b["pixels"] > 100 for b in pair):
                    return pair
                return None
            first, second = harness["wait_for"](blocks, "both solid blocks")
            label = f"{theme} {scale}x {'managed' if managed else 'direct'}"
            assert sock.exists() == managed, label
            for block in (first, second):
                assert block["pixels"] == block["width"] * block["height"], (label, block)
                assert 56 * scale < block["height"] < 76 * scale, (label, block)
            left, top, middle, bottom = first["bbox"]
            right = second["bbox"][2]
            assert second["bbox"] == (middle, top, right, bottom), (label, first, second)
            assert abs((middle - left) / 20 - (right - middle) / 12) < 0.16, label
            print("PASS", label, first["bbox"], second["bbox"], flush=True)
        finally:
            if ui is not None:
                ui.close()
            app.terminate()
            try:
                app.wait(timeout=5)
            except subprocess.TimeoutExpired:
                app.kill()
                app.wait()
            if sock.exists():
                harness["request"](sock, "shutdown", force=True)


if __name__ == "__main__":
    subprocess.run(["xvfb-run", "-a", "-s", "-screen 0 2560x1600x24",
                    sys.executable, "-c",
                    "import runpy,sys;runpy.run_path(sys.argv[1],run_name='__xvfb__')",
                    str(Path(__file__).resolve())], check=True)
elif __name__ == "__xvfb__":
    for scale in (1, 2):
        for managed in (False, True):
            for theme in ("dark", "light"):
                check(scale, theme, managed)
