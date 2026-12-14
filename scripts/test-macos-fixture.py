#!/usr/bin/env python3
"""Private PTY fixture for test-macos.py; not a general-purpose shell.

The controller and raw input remain inside its private temporary directory. The
fixture never reads user files, changes input sources, or contacts a network.
"""

import json
import os
from pathlib import Path
import re
import select
import signal
import sys
import termios
import time
import tty


# Keep these byte-for-byte expectations aligned with scripts/test-terminal.py.
KEY_CASES = [
    (b"\x1b[?1049h\x1b[>7u", "shift-return", b"\x1b[13;2u"),
    (b"", "alt-return", b"\x1b[13;3u"),
    (b"", "ctrl-return", b"\x1b[13;5u"),
    (b"", "return", b"\r"),
    (b"", "ctrl-j", b"\x1b[106;5u"),
    (b"\x1b[<u\x1b[>4;2m\x1b[>5u", "shift-return", b"\x1b[13;2u"),
    (b"\x1b[<u", "shift-return", b"\x1b[27;2;13~"),
    (b"\x1b[>4m\x1b[?1049l\x1b[>1u", "shift-up", b"\x1b[1;2A"),
    (b"\x1b[<u", "ctrl-j", b"\n"),
    (b"", "ctrl-c", b"\x03"),
]

PASTE_TEXT = "RETTY_NATIVE_PASTE echo $((7*7))\nsecond line\n"


def layout(port):
    """Return stable cell targets and loopback-only complete test URLs."""
    links = []
    for index in range(4):
        links.append({
            "id": f"osc8-{index + 1}",
            "row": index,
            "col": 0,
            "url": f"http://127.0.0.1:{port}/osc8/{index + 1}?value=a%2Fb#part-{index + 1}",
        })
    links.append({
        "id": "plain-text",
        "row": 4,
        "col": 5,
        "url": f"http://127.0.0.1:{port}/plain-text?value=a%2Fb#complete",
    })
    return {"links": links, "background": {"row": 6, "col": 12}}


def screen_bytes(port):
    """Four hard-newline OSC 8 segments, a literal URL, and solid SGR rows."""
    rows = []
    for index, item in enumerate(layout(port)["links"][:4], 1):
        # Explicit hard newlines are intentional: the destination is repeated,
        # never inferred by joining four unrelated terminal lines.
        rows.append(
            f"\x1b[{index};1H\x1b]8;;{item['url']}\x1b\\SEG{index}\x1b]8;;\x1b\\"
        )
    plain = layout(port)["links"][4]["url"]
    rows.append(f"\x1b[5;1HTEXT {plain}")
    rows.extend([
        "\x1b[7;1H\x1b[48;2;32;64;96m" + " " * 40 + "\x1b[0m",
        "\x1b[8;1H\x1b[48;2;32;64;96m" + " " * 40 + "\x1b[0m",
        "\x1b[9;1H\x1b[48;2;32;64;96m" + " " * 40 + "\x1b[0m",
        "\x1b[1;20H",
    ])
    return ("\x1b[H\x1b[2J" + "".join(rows)).encode()


def atomic_json(path, value):
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value), encoding="utf-8")
    temporary.replace(path)


class Fixture:
    def __init__(self):
        self.control = Path(os.environ["RETTY_TEST_CONTROL"])
        self.pid = os.getpid()
        self.stop = False
        self.pending = None
        self.commands = set()
        signal.signal(signal.SIGTERM, self.request_stop)
        signal.signal(signal.SIGHUP, self.request_stop)

    def request_stop(self, *_):
        self.stop = True

    def command_path(self, command_id):
        return self.control / f"command-{command_id}.json"

    def result_path(self, command_id):
        return self.control / f"result-{command_id}-{self.pid}.json"

    def read_input(self):
        data = bytearray()
        deadline = time.monotonic() + 2
        quiet = None
        while time.monotonic() < deadline:
            timeout = max(0, (quiet or deadline) - time.monotonic())
            if not select.select([0], [], [], timeout)[0]:
                if quiet is not None:
                    break
                continue
            chunk = os.read(0, 65536)
            if not chunk:
                break
            data.extend(chunk)
            quiet = time.monotonic() + 0.05
        return bytes(data)

    def run(self):
        tty.setraw(0)
        port = int(os.environ["RETTY_TEST_PORT"])
        os.write(1, screen_bytes(port))
        atomic_json(self.control / f"ready-{self.pid}.json", {
            "pid": self.pid,
            "layout": layout(port),
        })
        while not self.stop:
            for path in sorted(self.control.glob("command-*.json"), key=lambda p: int(p.stem.split("-")[1])):
                match = re.fullmatch(r"command-(\d+)\.json", path.name)
                if not match or path.name in self.commands:
                    continue
                self.commands.add(path.name)
                command = json.loads(path.read_text(encoding="utf-8"))
                if command.get("pid") not in (None, self.pid):
                    continue
                if command["action"] == "stop":
                    self.stop = True
                    break
                sequence = bytes.fromhex(command.get("sequence", ""))
                if sequence:
                    os.write(1, sequence)
                self.pending = int(match.group(1))
                atomic_json(self.control / f"armed-{self.pending}-{self.pid}.json", {"pid": self.pid})
            if self.stop:
                break
            timeout = 2 if self.pending is not None else 0.05
            if select.select([0], [], [], timeout)[0]:
                if self.pending is None:
                    # Preserve unexpected native input for failure diagnosis in
                    # the private directory, without placing it in any report.
                    with (self.control / f"unexpected-{self.pid}.bin").open("ab") as stream:
                        stream.write(os.read(0, 65536))
                    continue
                data = self.read_input()
                atomic_json(self.result_path(self.pending), {
                    "pid": self.pid,
                    "hex": data.hex(),
                })
                self.pending = None
        atomic_json(self.control / f"exited-{self.pid}.json", {"pid": self.pid})
        return 0


def main():
    if os.environ.get("RETTY_TEST_CONTROL") and os.environ.get("RETTY_TEST_PORT"):
        raise SystemExit(Fixture().run())
    raise SystemExit("This file is a controlled PTY fixture, run scripts/test-macos.sh instead.")


if __name__ == "__main__":
    main()
