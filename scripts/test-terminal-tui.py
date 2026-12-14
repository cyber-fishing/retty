#!/usr/bin/env python3
"""Drive Vim directly and in tmux with XTest inside a private Retty desktop."""
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def run(managed):
    harness = runpy.run_path(str(ROOT / "scripts/test-desktop.py"))
    wait = harness["wait_for"]
    build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", ROOT / "target/release"))
    with tempfile.TemporaryDirectory(prefix="retty-tui-", dir="/tmp") as folder:
        root = Path(folder)
        sock = root / "retty/daemon.sock"
        mux = root / "mux"
        editor = root / "editor"
        editor.write_text("""#!/bin/sh
exec vim -N -n -X -u NONE -i NONE --noplugin -c 'call writefile(["ready"], "ready")' "$1"
""")
        editor.chmod(0o700)
        probe = root / "shell"
        probe.write_text("""#!/bin/sh
set -eu
cd "$HOME"
export SHELL=/bin/sh
./editor standalone
tmux -f /dev/null -S "$HOME/mux" new-session ./editor multiplexed
printf 'ready' > returned
read -r result
printf '%s' "$result" > input
exec sleep 15
""")
        probe.chmod(0o700)
        env = dict(PATH="/usr/bin:/bin", LANG="C.UTF-8", HOME=folder,
                   DISPLAY=os.environ["DISPLAY"], XAUTHORITY=os.environ["XAUTHORITY"],
                   XDG_RUNTIME_DIR=folder, XDG_SESSION_TYPE="x11",
                   SHELL=str(probe), RETTY_CONFIG_DIR=str(root / "cfg"))
        if not managed:
            env["RETTY_NO_DAEMON"] = "1"
        app = subprocess.Popen([str((build / "retty").resolve())], env=env, cwd=root)
        ui = None
        try:
            ui = harness["Desktop"]()
            for name in ("standalone", "multiplexed"):
                ready = root / "ready"
                wait(ready.exists, f"Vim startup ({name})")
                ready.unlink()
                assert sock.exists() == managed
                ui.type_text("iac")
                ui.keys("Left")
                ui.keys("b")
                ui.keys("Return")
                ui.type_text("def")
                ui.keys("Escape")
                ui.keys("Shift_L", "z")
                ui.keys("Shift_L", "z")
                result = root / name
                wait(lambda: result.exists() and result.stat().st_size, f"Vim save ({name})")
                assert result.read_bytes() == b"ab\ndefc\n", (name, result.read_bytes())
            wait((root / "returned").exists, "return to shell")
            ui.type_text("shell42")
            ui.keys("Return")
            wait((root / "input").exists, "shell input")
            assert (root / "input").read_bytes() == b"shell42"
            print("PASS", "managed" if managed else "direct", "Vim, tmux and shell input")
        finally:
            if ui is not None:
                ui.close()
            if mux.exists():
                subprocess.run(["tmux", "-S", str(mux), "kill-server"], env=env,
                               stderr=subprocess.DEVNULL, timeout=3)
            app.terminate()
            try:
                app.wait(timeout=5)
            except subprocess.TimeoutExpired:
                app.kill()
                app.wait()
            if sock.exists():
                harness["request"](sock, "shutdown", force=True)


if __name__ == "__main__":
    for program in ("tmux", "vim"):
        if not shutil.which(program, path="/usr/bin:/bin"):
            sys.exit(f"Missing test dependency: {program}")
    subprocess.run(["xvfb-run", "-a", "-s", "-screen 0 1280x800x24", sys.executable,
                    "-c", "import runpy,sys;runpy.run_path(sys.argv[1],run_name='__xvfb__')",
                    str(Path(__file__).resolve())], check=True)
elif __name__ == "__xvfb__":
    run(False)
    run(True)
