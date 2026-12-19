#!/bin/sh
# Validate the archived files and installer on their native runner. Only copy
# the four expected assets into the supplied empty artifact directory.
set -eu
cd "$(dirname "$0")/.."
dest=${1:?provide an artifact directory}
rm -rf "$dest"
mkdir -p "$dest"
dest=$(cd "$dest" && pwd -P)
release=$(cd "${CARGO_TARGET_DIR:-target}/release" && pwd -P)
work=$(mktemp -d)
mount="$work/volume"
cleanup() {
    if [ -n "${mounted:-}" ]; then hdiutil detach "$mount" || return 1; fi
    rm -rf "$work"
}
trap cleanup EXIT
version=$(cargo pkgid -p retty --locked | sed -E 's/.*[#@]//')
case "$(uname -m)" in
    aarch64|arm64) cpu=aarch64; deb=arm64; mac=arm64 ;;
    x86_64) cpu=x86_64; deb=amd64; mac=x86_64 ;;
    *) exit 2 ;;
esac
case "$(uname -s)" in
    Linux) os=linux; installer="retty_${version}_${deb}.deb" ;;
    Darwin) os=macos; installer="Retty-$version-$mac.dmg" ;;
    *) exit 2 ;;
esac
name="retty-$os-$cpu"
for file in "$installer" "$name.tar.gz"; do
    test -s "$release/$file"
    cp "$release/$file" "$release/$file.sha256" "$dest/"
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$dest" && sha256sum -c "$file.sha256")
    else
        (cd "$dest" && shasum -a 256 -c "$file.sha256")
    fi
done

# Verify the packaged copies, not the Cargo workspace. Both clients need to
# carry both server binaries even when launched without a daemons/ sibling.
check_cli() {
    daemon=$("$1/retty-daemon" --version)
    test -n "$daemon"
    test "$("$1/retty" --version)" = "$(printf 'retty %s\ndaemon %s' "$version" "$daemon")"
}
tar -xzf "$dest/$name.tar.gz" -C "$work"
root="$work/$name"
check_cli "$root"
if [ "$os" = linux ]; then
    test "$(dpkg-deb -f "$dest/$installer" Architecture)" = "$deb"
    test "$(dpkg-deb -f "$dest/$installer" Version)" = "$version"
    dpkg-deb -x "$dest/$installer" "$work/install"
    desktop-file-validate "$work/install/usr/share/applications/retty.desktop"
    test -f "$work/install/usr/share/icons/hicolor/scalable/apps/retty.svg"
    check_cli "$work/install/usr/bin"
    test "$("$root/daemons/retty-daemon-linux-$cpu" --version)" = "$("$root/retty-daemon" --version)"
    helper_ver=$("$root/retty-net-helper" --version)
    case "$helper_ver" in
        "retty-net-helper $version ($version+helper.2+"*")") ;;
        *) echo "Unexpected retty-net-helper --version format: $helper_ver" >&2; exit 1 ;;
    esac
    test "$("$root/helpers/retty-net-helper-linux-$cpu" --version)" = "$helper_ver"
    test "$("$work/install/usr/bin/retty-net-helper" --version)" = "$helper_ver"
    test "$("$work/install/usr/lib/retty/helpers/retty-net-helper-linux-$cpu" --version)" = "$helper_ver"
    packaged="$work/install/usr/lib/retty/retty"
else
    codesign --verify --deep --strict "$root/Retty.app"
    mkdir "$mount"
    hdiutil attach "$dest/$installer" -mountpoint "$mount" -nobrowse -readonly
    mounted=yes
    test "$(readlink "$mount/Applications")" = /Applications
    app="$mount/Retty.app"
    test -s "$app/Contents/Resources/retty.icns"
    plutil -lint "$app/Contents/Info.plist"
    codesign --verify --deep --strict "$app"
    check_cli "$app/Contents/MacOS"
    packaged="$app/Contents/MacOS/retty"
    lipo "$packaged" -verify_arch "$mac"
fi
python3 - "$packaged" "$root/daemons" "$root/helpers" <<'PY'
from pathlib import Path
import stat
import sys

client = Path(sys.argv[1]).read_bytes()
for arch in ('x86_64', 'aarch64'):
    for directory, prefix in ((sys.argv[2], 'retty-daemon-linux'), (sys.argv[3], 'retty-net-helper-linux')):
        path = Path(directory) / f'{prefix}-{arch}'
        if not path.is_file():
            raise SystemExit(f"Missing packaged payload: {path}")
        mode = stat.S_IMODE(path.stat().st_mode)
        if (mode & 0o555) != 0o555:
            raise SystemExit(f"Payload lacks world-executable bits (0755 expected): {path} ({oct(mode)})")
        data = path.read_bytes()
        if not data.startswith(b'\x7fELF') or data not in client:
            raise SystemExit(f"Missing or stale embedded payload: {path.name}")
PY
