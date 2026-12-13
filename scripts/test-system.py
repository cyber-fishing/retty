#!/usr/bin/env python3
"""Exercise Retty's real tray and file handlers on a private Linux display/session bus.

Requires the test-desktop.py dependencies plus python3-dbus, python3-gi and dbus-run-session.
The file chooser, default application and file manager are test doubles.
Only a temporary file is selected. No click or D-Bus call reaches the user's desktop.
"""
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import threading
import time

if __name__ == "__main__":
    subprocess.run([
        "dbus-run-session", "--", "xvfb-run", "-a", "-s", "-screen 0 1280x800x24",
        sys.executable, "-c",
        'import sys,runpy;runpy.run_path(sys.argv[1],run_name="__private__")',
        __file__,
    ], check=True)
    sys.exit()

if __name__ != "__private__":
    raise RuntimeError("Run this script inside its private desktop wrapper")

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

desktop = runpy.run_path(str(Path(__file__).with_name("test-desktop.py")))
wait_for = desktop["wait_for"]
DBusGMainLoop(set_as_default=True)
WATCHER = "org.kde.StatusNotifierWatcher"
MANAGER = "org.freedesktop.FileManager1"


class TrayHost(dbus.service.Object):
    item = None

    @dbus.service.method(WATCHER, in_signature="s", out_signature="")
    def RegisterStatusNotifierItem(self, name):
        self.item = name

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="ss", out_signature="v")
    def Get(self, interface, key):
        if key == "IsStatusNotifierHostRegistered":
            return dbus.Boolean(True)
        raise dbus.DBusException("no such property")


class FileManager(dbus.service.Object):
    files = []

    @dbus.service.method(MANAGER, in_signature="ass", out_signature="")
    def ShowItems(self, uris, _):
        self.files.extend(str(uri) for uri in uris)


class OpenPortal(dbus.service.Object):
    @dbus.service.method("org.freedesktop.portal.OpenURI", in_signature="sha{sv}",
                         out_signature="o", sender_keyword="sender")
    def OpenFile(self, parent, file, options, sender=None):
        with os.fdopen(file.take(), "rb") as f:
            self.opened.append(Path(os.readlink(f"/proc/self/fd/{f.fileno()}")))
        return self.respond(sender, options["handle_token"], {})


class FilePortal(OpenPortal):
    outgoing = None
    chosen = 0
    cancelled = 0
    opened = []

    def respond(self, sender, token, results, status=0):
        caller = sender.lstrip(":").replace(".", "_")
        path = "/org/freedesktop/portal/desktop/request/" + caller + "/" + token

        def finish():
            msg = dbus.lowlevel.SignalMessage(path, "org.freedesktop.portal.Request", "Response")
            msg.set_destination(sender)
            msg.append(dbus.UInt32(status), results, signature="ua{sv}")
            self.connection.send_message(msg)
            return False

        GLib.timeout_add(60, finish)
        return dbus.ObjectPath(path)

    @dbus.service.method("org.freedesktop.portal.FileChooser", in_signature="ssa{sv}",
                         out_signature="o", sender_keyword="sender")
    def OpenFile(self, parent, title, options, sender=None):
        assert options.get("multiple"), "outgoing picker must support multiple files"
        if not self.cancelled:
            self.cancelled += 1
            return self.respond(sender, options["handle_token"], {}, status=1)
        self.chosen += 1
        return self.respond(sender, options["handle_token"], {
            "uris": dbus.Array([self.outgoing.as_uri()], signature="s")
        })

def verify(tmp):
    build = Path(os.environ.get("RETTY_TEST_BUILD_DIR", "target/release")).resolve()
    runtime = tmp / "run"
    runtime.mkdir(mode=0o700)
    config = tmp / "config"
    config.mkdir()
    (config / "config.json").write_text('{"show_tray":true}')
    path = runtime / "retty" / "daemon.sock"
    env = dict(os.environ, HOME=str(tmp), SHELL="/bin/sh", XDG_RUNTIME_DIR=str(runtime),
               GIO_USE_VFS="local", LANGUAGE="en_US", RETTY_CONFIG_DIR=str(config), PATH=f"{build}:{os.environ['PATH']}")
    for key in ("RETTY_NO_DAEMON", "RETTY_SOCKET", "RETTY_CLI", "WAYLAND_DISPLAY", "XDG_CONFIG_HOME"):
        env.pop(key, None)
    bus = dbus.SessionBus(private=True)
    host = TrayHost(dbus.service.BusName(WATCHER, bus), "/StatusNotifierWatcher")
    manager = FileManager(dbus.service.BusName(MANAGER, bus), "/org/freedesktop/FileManager1")
    portal = FilePortal(dbus.service.BusName("org.freedesktop.portal.Desktop", bus),
                        "/org/freedesktop/portal/desktop")
    portal.outgoing=tmp / "桌面文件 1.txt"
    portal.outgoing.write_text("outbound")
    loop = GLib.MainLoop()
    thread = threading.Thread(target=loop.run, daemon=True)
    thread.start()
    server = subprocess.Popen([build / "retty-daemon", "--socket", path], env=env, cwd=tmp)
    app = None
    try:
        wait_for(path.is_socket, "daemon startup")
        app = subprocess.Popen([build / "retty"], env=env, cwd=tmp)
        ui = desktop["Desktop"]()
        address = wait_for(lambda: host.item, "status notifier registration")
        client = dbus.SessionBus(private=True)
        menu = dbus.Interface(client.get_object(address, "/MenuBar"), "com.canonical.dbusmenu")

        def entries():
            _, (_, _, children) = menu.GetLayout(0, -1, dbus.Array([], signature="s"))
            return {" ".join(str(p["label"]).split()): key for key, p, _ in children if "label" in p}

        def click(label):
            items = entries()
            key = next(k for name, k in items.items() if name.startswith(label))
            menu.Event(key, "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))
            time.sleep(0.45)

        wait_for(lambda: "Running terminals 1 · Online servers 0" in entries(), "running count")
        ui.keys("Control_L", "Shift_L", "t")
        wait_for(lambda: "Running terminals 2 · Online servers 0" in entries(), "updated count")
        print("PASS  status item registration and running terminal counts")
        source = tmp / "测评报告 v1.0.txt"
        source.write_text("trial 7")
        sent = json.loads(subprocess.check_output(
            [build / "retty", "send", "--json", "--", source], env=env, cwd=tmp))[0]
        file = config / "inbox" / sent["id"] / "files" / source.name
        wait_for(lambda: "Transfers · Unread 1" in entries(), "tray unread count")
        assert file.read_bytes() == source.read_bytes()
        click("Transfers")
        ui.click(1233, 185)  # More on a completed receipt
        ui.capture("receipt-menu")
        assert "Transfers · Unread 1" in entries()
        assert not (manager.files or portal.opened or portal.chosen)
        ui.keys("Escape")
        time.sleep(0.3)
        ui.click(986, 184)
        wait_for(lambda: portal.opened, "open with the default application")
        wait_for(lambda: "Transfers · Unread 0" in entries(), "mark read after open")
        assert portal.opened == [file]
        assert not portal.chosen
        ui.click(1201, 185)
        wait_for(lambda: manager.files, "reveal in the file manager")
        assert manager.files == [file.as_uri()], manager.files
        print("PASS  default application and file manager receive exactly the chosen local receipt")
        ui.click(943, 761)
        ui.capture("send-picker")
        ui.click(1187, 214)  # Cancel the multi-file picker
        wait_for(lambda: portal.cancelled, "cancel send")
        time.sleep(0.35)
        assert not (tmp / ".retty/inbox").exists()
        ui.click(1187, 214)
        wait_for(lambda: portal.chosen, "send selected files")
        wait_for((config / "inbox/sent.json").is_file, "write outgoing receipt")
        delivered = json.loads(subprocess.check_output(
            [build / "retty", "inbox", "--json"], env=env, cwd=tmp))
        assert len(delivered) == 1
        copy = Path(delivered[0]["path"])
        assert copy.name == portal.outgoing.name and copy.read_bytes() == portal.outgoing.read_bytes()
        ui.capture("sent")
        assert portal.opened == [file]
        print("PASS  cancellation and desktop-to-agent file delivery")
        ui.keys("Escape")
        time.sleep(0.3)
        click("Settings")
        ui.click(568, 166)
        ui.capture("tray-settings")
        ui.click(906, 589)  # Hide tray icon, then show it again without restarting.
        ui.click(900, 683)
        wait_for(lambda: not client.name_has_owner(address), "remove tray icon")
        ui.keys("Control_L", "comma")
        time.sleep(0.45)
        ui.click(568, 166)
        ui.click(906, 589)
        ui.click(900, 683)
        wait_for(lambda: host.item != address, "register new status item")
        menu = dbus.Interface(client.get_object(host.item, "/MenuBar"), "com.canonical.dbusmenu")
        wait_for(lambda: "Transfers · Unread 0" in entries(), "restored tray")
        click("Quit Retty")
        assert app.wait(timeout=8) == 0
        print("PASS  menu settings, hide, show and quit")
    except Exception:
        if app is not None and app.poll() is None and "ui" in locals():
            ui.capture("failure")
        raise
    finally:
        for process in (app, server):
            if process is not None and process.poll() is None:
                process.terminate()
                process.wait(timeout=6)
        loop.quit()
        thread.join(timeout=2)


with tempfile.TemporaryDirectory(prefix="retty-system-", dir="/tmp") as directory:
    verify(Path(directory))
