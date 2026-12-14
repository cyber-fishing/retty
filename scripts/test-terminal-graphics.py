#!/usr/bin/env python3
"""Exercise bitmap graphics in a real Rune window on a private Linux Xvfb.

Run from the checkout, for example:
    RETTY_TEST_BUILD_DIR=target/debug python3 scripts/test-terminal-graphics.py

Requires Xvfb, xwininfo, XTest and Pillow (including ImageGrab's XCB support).
The isolated shell makes no network connections and never accesses a clipboard.
"""
import base64
import json
import os
from pathlib import Path
import re
import runpy
import select
import struct
import subprocess
import sys
import tempfile
import time
import traceback
import tty
import zlib

from PIL import ImageChops, ImageGrab


ROOT = Path(__file__).resolve().parent.parent
PROTOCOLS = ("kitty", "sixel", "iterm2")
TARGET_ROW, TARGET_COL = 6, 9
CELL_COLS, CELL_ROWS = 9, 3
PIXEL_WIDTH, PIXEL_HEIGHT = 72, 48
ST = b"\x1b\\"


def write_all(data):
    view = memoryview(data)
    while view:
        view = view[os.write(1, view):]


def png_chunk(kind, payload):
    checksum = zlib.crc32(kind + payload) & 0xFFFFFFFF
    return struct.pack("!I", len(payload)) + kind + payload + struct.pack("!I", checksum)


def solid_green_png():
    """Construct a dependency-free RGB PNG; no fixture file or network is needed."""
    header = struct.pack("!IIBBBBB", PIXEL_WIDTH, PIXEL_HEIGHT, 8, 2, 0, 0, 0)
    row = b"\0" + bytes((0, 255, 0)) * PIXEL_WIDTH
    return (b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", header)
            + png_chunk(b"IDAT", zlib.compress(row * PIXEL_HEIGHT, level=9))
            + png_chunk(b"IEND", b""))


def graphics_sequence(protocol, scale=1):
    if protocol == "kitty":
        # f=24 is direct RGB, a=T transmits and displays, and C=1 explicitly
        # requires the cursor to remain at the image's origin.
        rgb = bytes((0, 255, 0)) * (PIXEL_WIDTH * PIXEL_HEIGHT)
        control = (f"q=2,a=T,i=41,f=24,s={PIXEL_WIDTH},v={PIXEL_HEIGHT},"
                   f"c={CELL_COLS * scale},r={CELL_ROWS * scale},C=1").encode()
        return b"\x1b_G" + control + b";" + base64.b64encode(rgb) + ST
    if protocol == "sixel":
        # Native-pixel images grow at 2x rather than being stretched to cells.
        width, height = PIXEL_WIDTH * scale, PIXEL_HEIGHT * scale
        bands = b"-".join([f"#42!{width}~".encode()] * (height // 6))
        return (b"\x1bP0;0;0q" + f"\"1;1;{width};{height}#42;2;0;100;0".encode()
                + bands + ST)
    if protocol == "iterm2":
        image = solid_green_png()
        options = (f"File=inline=1;size={len(image)};width={CELL_COLS * scale};"
                   f"height={CELL_ROWS * scale};preserveAspectRatio=0:").encode()
        return b"\x1b]1337;" + options + base64.b64encode(image) + b"\x07"
    raise ValueError(protocol)


def cursor_position():
    """Read the actual parser's CPR answer, in both direct and managed modes."""
    write_all(b"\x1b[6n")
    response = bytearray()
    deadline = time.monotonic() + 4
    while (remaining := deadline - time.monotonic()) > 0:
        if not select.select([0], [], [], remaining)[0]:
            break
        data = os.read(0, 4096)
        if not data:
            break
        response.extend(data)
        if match := re.search(rb"\x1b\[(\d+);(\d+)R", response):
            return [int(match.group(1)), int(match.group(2))]
        if len(response) > 8192:
            break
    raise RuntimeError(f"no cursor position report: {bytes(response).hex()}")


def atomic_json(name, value):
    home = Path.home()
    temporary = home / f".{name}.tmp"
    temporary.write_text(json.dumps(value), encoding="utf-8")
    temporary.replace(home / f"{name}.json")


def wait_for_gate(name):
    path = Path.home() / name
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if path.exists():
            return
        time.sleep(0.02)
    raise TimeoutError(f"visual harness did not open gate {name}")


def probe():
    tty.setraw(0)
    time.sleep(0.65)  # Let a cold renderer attach before the first clear.
    write_all(b"\x1b[?25l")
    target = f"\x1b[{TARGET_ROW};{TARGET_COL}H".encode()
    for protocol in PROTOCOLS:
        write_all(b"\x1b[2J\x1b[H")
        home = cursor_position()

        # A one-cell ANSI background is a measured visual cursor anchor. The
        # harness finds this rectangle first, so no pane pixel origin is assumed.
        write_all(target + b"\x1b[48;2;255;0;255m \x1b[0m")
        atomic_json(f"{protocol}-clear", {"home": home})
        wait_for_gate(f"{protocol}.draw")

        write_all(target)
        before = cursor_position()
        write_all(graphics_sequence(protocol))
        after = cursor_position()
        atomic_json(f"{protocol}-drawn", {"before": before, "after": after})
        wait_for_gate(f"{protocol}.scale")

        # Clearing the first image must leave no old pixels under the 2x image.
        write_all(b"\x1b[2J" + target)
        atomic_json(f"{protocol}-cleared", {"ready": True})
        wait_for_gate(f"{protocol}.scale-draw")
        write_all(graphics_sequence(protocol, scale=2))
        atomic_json(f"{protocol}-scaled", {"ready": True})
        wait_for_gate(f"{protocol}.scroll")

        # Six rows move the 2x image's top one row above the viewport. This
        # checks partial clipping rather than dropping the whole placement.
        write_all(b"\x1b[6S")
        atomic_json(f"{protocol}-scrolled", {"ready": True})
        wait_for_gate(f"{protocol}.delete")

        if protocol == "kitty":
            write_all(b"\x1b_Ga=d,d=i,i=41,q=2" + ST)
        else:
            write_all(b"\x1b[2J")
        write_all(b"after")
        atomic_json(f"{protocol}-deleted", {"ready": True})
        wait_for_gate(f"{protocol}.next")

    write_all(b"\x1b[2J\x1b[H")
    home = cursor_position()
    write_all(b"\x1b[?25h")
    atomic_json("done", {"home": home})
    time.sleep(20)


def child():
    try:
        probe()
    except Exception as error:
        atomic_json("child-error", {
            "error": repr(error),
            "traceback": traceback.format_exc(),
        })
        raise


def window_bounds(ui):
    window = ui.window()
    assert window, "Rune window disappeared"
    info = subprocess.check_output(["xwininfo", "-id", str(window)], text=True)
    fields = {}
    for line in info.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            fields[key.strip()] = value.strip()
    try:
        left = int(fields["Absolute upper-left X"])
        top = int(fields["Absolute upper-left Y"])
        width = int(fields["Width"])
        height = int(fields["Height"])
    except (KeyError, ValueError) as error:
        raise AssertionError(f"unexpected xwininfo output:\n{info}") from error
    assert width > 0 and height > 0
    return left, top, left + width, top + height


def resize_window(ui, width, height):
    ui.x.XResizeWindow(ui.display, ui.window(), width, height)
    ui.x.XFlush(ui.display)


def capture(ui):
    # Crop the real X11 Rune window, rather than treating screen coordinates as
    # terminal-cell coordinates. Xvfb contains no unrelated user windows.
    return ImageGrab.grab(bbox=window_bounds(ui), xdisplay=os.environ["DISPLAY"])


def save_screenshot(image, label):
    if directory := os.environ.get("RETTY_TEST_SCREENSHOTS"):
        path = Path(directory)
        path.mkdir(parents=True, exist_ok=True)
        image.save(path / f"graphics-{label}.png")


def color_mask(image, color):
    red, green, blue = image.convert("RGB").split()
    limits = {
        "green": ((0, 32), (224, 255), (0, 32)),
        "magenta": ((192, 255), (0, 64), (192, 255)),
    }[color]
    masks = [
        channel.point(lambda value, low=low, high=high: 255 if low <= value <= high else 0)
        for channel, (low, high) in zip((red, green, blue), limits)
    ]
    return ImageChops.multiply(ImageChops.multiply(masks[0], masks[1]), masks[2])


def color_rectangle(image, color):
    mask = color_mask(image, color)
    bbox = mask.getbbox()
    if bbox is None:
        return {"pixels": 0, "bbox": None, "width": 0, "height": 0, "coverage": 0}
    left, top, right, bottom = bbox
    width, height = right - left, bottom - top
    pixels = mask.histogram()[255]
    return {
        "pixels": pixels,
        "bbox": bbox,
        "width": width,
        "height": height,
        "coverage": round(pixels / (width * height), 4),
    }


def valid_anchor(anchor):
    return (anchor["width"] >= 3 and anchor["height"] >= 6
            # Fractional font metrics can leave one partially covered edge column.
            and anchor["pixels"] >= (anchor["width"] - 1) * anchor["height"])


def valid_green(block):
    if (block["width"] < 32 or block["height"] < 18
            or block["coverage"] < 0.94):
        return False
    return True


def wait_visual(ui, label, accept):
    deadline = time.monotonic() + 15
    detail = "no capture"
    image = None
    while time.monotonic() < deadline:
        image = capture(ui)
        accepted, detail = accept(image)
        if accepted:
            save_screenshot(image, label)
            return image, detail
        time.sleep(0.05)
    if image is not None:
        save_screenshot(image, f"failure-{label}")
    raise AssertionError(f"{label}: {detail}")


def clear_acceptor():
    def accept(image):
        green = color_rectangle(image, "green")
        anchor = color_rectangle(image, "magenta")
        detail = {"green": green, "anchor": anchor}
        return green["pixels"] == 0 and valid_anchor(anchor), detail
    return accept


def drawn_acceptor(anchor, protocol, scale=1):
    def accept(image):
        block = color_rectangle(image, "green")
        valid = valid_green(block)
        if valid:
            left, top, _, _ = block["bbox"]
            anchor_left, anchor_top, _, _ = anchor["bbox"]
            valid = abs(left - anchor_left) <= 2 and abs(top - anchor_top) <= 2
        if valid and protocol == "sixel":
            valid = (abs(block["width"] - PIXEL_WIDTH * scale) <= 1
                     and abs(block["height"] - PIXEL_HEIGHT * scale) <= 1)
        elif valid:
            # Use the measured cell size, with tolerance for fractional font metrics.
            expected_width = CELL_COLS * scale * anchor["width"]
            expected_height = CELL_ROWS * scale * anchor["height"]
            valid = (abs(block["width"] - expected_width) <= max(3, expected_width * 0.25)
                     and abs(block["height"] - expected_height) <= max(3, expected_height * 0.25))
        return valid, {"green": block, "anchor": anchor}
    return accept


def same_picture_acceptor(expected):
    def accept(image):
        block = color_rectangle(image, "green")
        valid = valid_green(block)
        if valid and expected["bbox"] is not None:
            valid = all(abs(a - b) <= 3 for a, b in zip(block["bbox"], expected["bbox"]))
        return valid, {"green": block, "expected": expected}
    return accept


def partially_scrolled_acceptor(before, anchor):
    def accept(image):
        block = color_rectangle(image, "green")
        valid = valid_green(block)
        if valid:
            old_left, old_top, old_right, old_bottom = before["bbox"]
            left, top, right, bottom = block["bbox"]
            # The image starts in row 6 (one-based). Scrolling 6 rows
            # clips one row at the terminal edge below the tab bar.
            cell = anchor["height"]
            expected_top = old_top - (TARGET_ROW - 1) * cell
            expected_height = old_bottom - old_top - cell
            valid = (abs(left - old_left) <= 2 and abs(right - old_right) <= 3
                     and abs(top - expected_top) <= 3
                     and abs(bottom - top - expected_height) <= max(3, anchor["height"] * 0.3))
        return valid, {"green": block, "before": before, "anchor": anchor}
    return accept


def no_green_acceptor(image):
    block = color_rectangle(image, "green")
    return block["pixels"] == 0, {"green": block}


def final_clear_acceptor(image):
    green = color_rectangle(image, "green")
    magenta = color_rectangle(image, "magenta")
    detail = {"green": green, "magenta": magenta}
    return green["pixels"] == 0 and magenta["pixels"] == 0, detail


def read_stage(tmp, name, wait):
    error = tmp / "child-error.json"

    def load():
        if error.exists():
            raise RuntimeError(error.read_text(encoding="utf-8"))
        path = tmp / f"{name}.json"
        return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None

    return wait(load, f"PTY stage {name}", 20)


def stop_app(ui, app):
    if ui is not None:
        ui.close()
    if app.poll() is None:
        app.terminate()
        try:
            app.wait(timeout=4)
        except subprocess.TimeoutExpired:
            app.kill()
            app.wait(timeout=4)


def run(mode):
    harness = runpy.run_path(str(ROOT / "scripts" / "test-desktop.py"))
    wait, request = harness["wait_for"], harness["request"]
    with tempfile.TemporaryDirectory(prefix="retty-graphics-", dir="/tmp") as directory:
        tmp = Path(directory)
        shell = tmp / "probe"
        shell.write_text(Path(__file__).read_text(encoding="utf-8"), encoding="utf-8")
        shell.chmod(0o700)
        sock = tmp / "retty" / "daemon.sock"
        env = dict(
            os.environ,
            HOME=str(tmp),
            XDG_RUNTIME_DIR=str(tmp),
            RETTY_CONFIG_DIR=str(tmp / "cfg"),
            XDG_SESSION_TYPE="x11",
            SHELL=str(shell),
            RETTY_GRAPHICS_CHILD="1",
        )
        for key in ("RETTY_CLI", "RETTY_NO_DAEMON", "RETTY_DAEMON_DIR", "WAYLAND_DISPLAY",
                    "RETTY_SOCKET", "XDG_CONFIG_HOME", "DBUS_SESSION_BUS_ADDRESS"):
            env.pop(key, None)
        if mode == "direct":
            env["RETTY_NO_DAEMON"] = "1"
        build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", str(ROOT / "target" / "release")))
        app = subprocess.Popen([(build / "retty").resolve()], env=env, cwd=tmp)
        ui = None
        try:
            ui = harness["Desktop"]()
            assert sock.exists() == (mode == "managed"), "unexpected daemon mode"
            for protocol in PROTOCOLS:
                cleared = read_stage(tmp, f"{protocol}-clear", wait)
                assert cleared["home"] == [1, 1], (mode, protocol, cleared)
                _, detail = wait_visual(
                    ui, f"{mode}-{protocol}-clear", clear_acceptor())
                anchor = detail["anchor"]

                (tmp / f"{protocol}.draw").touch()
                drawn = read_stage(tmp, f"{protocol}-drawn", wait)
                assert drawn["before"] == [TARGET_ROW, TARGET_COL], (mode, protocol, drawn)
                if protocol == "kitty":
                    assert drawn["after"] == drawn["before"], (
                        "Kitty C=1 moved the cursor", mode, drawn)
                _, result = wait_visual(
                    ui, f"{mode}-{protocol}", drawn_acceptor(anchor, protocol))
                print(f"PASS {mode:7} {protocol:6} cursor={drawn['after']} "
                      f"green={result['green']['bbox']}", flush=True)

                # Resizing the real window must not change the cell anchor or
                # cumulative scale. The same acceptor is used after reattach.
                expected = result["green"]
                left, top, right, bottom = window_bounds(ui)
                resize_window(ui, right - left - 96, bottom - top)
                wait_visual(ui, f"{mode}-{protocol}-resize-smaller",
                            same_picture_acceptor(expected))
                resize_window(ui, right - left, bottom - top)
                wait_visual(ui, f"{mode}-{protocol}-resize-restored",
                            same_picture_acceptor(expected))
                if mode == "managed":
                    stop_app(ui, app)
                    ui = None
                    app = subprocess.Popen([(build / "retty").resolve()], env=env, cwd=tmp)
                    ui = harness["Desktop"]()
                    assert sock.exists(), "managed daemon disappeared during reattach"
                    wait_visual(ui, f"{mode}-{protocol}-reattach",
                                same_picture_acceptor(expected))
                    print(f"PASS managed {protocol:6} resize and reattach", flush=True)
                else:
                    print(f"PASS direct  {protocol:6} resize", flush=True)

                (tmp / f"{protocol}.scale").touch()
                read_stage(tmp, f"{protocol}-cleared", wait)
                wait_visual(ui, f"{mode}-{protocol}-replace-clear", no_green_acceptor)
                (tmp / f"{protocol}.scale-draw").touch()
                read_stage(tmp, f"{protocol}-scaled", wait)
                _, scaled = wait_visual(ui, f"{mode}-{protocol}-2x",
                                        drawn_acceptor(anchor, protocol, scale=2))
                print(f"PASS {mode:7} {protocol:6} 2x "
                      f"green={scaled['green']['bbox']}", flush=True)

                (tmp / f"{protocol}.scroll").touch()
                read_stage(tmp, f"{protocol}-scrolled", wait)
                wait_visual(ui, f"{mode}-{protocol}-scroll-clip",
                            partially_scrolled_acceptor(scaled["green"], anchor))
                print(f"PASS {mode:7} {protocol:6} partial scroll clipping", flush=True)

                (tmp / f"{protocol}.delete").touch()
                read_stage(tmp, f"{protocol}-deleted", wait)
                wait_visual(ui, f"{mode}-{protocol}-deleted", no_green_acceptor)
                print(f"PASS {mode:7} {protocol:6} delete/clear without residue", flush=True)
                (tmp / f"{protocol}.next").touch()

            done = read_stage(tmp, "done", wait)
            assert done["home"] == [1, 1], (mode, done)
            wait_visual(ui, f"{mode}-final-clear", final_clear_acceptor)
            print(f"PASS {mode:7} clear, home and bitmap rendering for all protocols", flush=True)
        finally:
            stop_app(ui, app)
            if mode == "managed" and sock.exists():
                request(sock, "shutdown", force=True)


if __name__ == "__main__":
    if os.environ.get("RETTY_GRAPHICS_CHILD") == "1" and Path(__file__) == Path.home() / "probe":
        child()
    else:
        # There is deliberately no option to send focus events to the user's display.
        subprocess.run([
            "xvfb-run", "-a", "-s", "-screen 0 1280x800x24",
            sys.executable, "-c",
            "import sys,runpy; runpy.run_path(sys.argv[1], run_name='__xvfb__')",
            str(Path(__file__).resolve()),
        ], check=True)
elif __name__ == "__xvfb__":
    run("direct")
    run("managed")
