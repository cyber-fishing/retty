#!/bin/sh
# Produce a self-contained directory of server payloads beside the desktop client.
set -eu
cd "$(dirname "$0")/.."
out=${CARGO_TARGET_DIR:-target}
case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) echo 'The Retty desktop requires Linux or macOS.' >&2; exit 1 ;;
esac
case "$(uname -m)" in
    arm64|aarch64) cpu=aarch64 ;;
    amd64|x86_64) cpu=x86_64 ;;
    *) cpu=$(uname -m) ;;
esac
# Optional Debian-style sysroot for a lower Linux glibc requirement. Limit
# the override to the two native links. The server payloads stay static.
if [ "$os" = linux ] && [ -n "${RETTY_LINUX_SYSROOT:-}" ]; then
    root=$(cd "$RETTY_LINUX_SYSROOT" && pwd -P)
    triple="$cpu-linux-gnu"
    cargo rustc --locked --release -p retty-daemon --bin retty-daemon -- \
        -L "native=$root/usr/lib/$triple" -L "native=$root/lib/$triple" \
        -C "link-arg=--sysroot=$root" -C "link-arg=-B$root/usr/lib/$triple/"
else
    cargo build --locked --release -p retty-daemon
fi
mkdir -p "$out/release/daemons"
for arch in x86_64 aarch64; do
    target="$arch-unknown-linux-musl"
    cargo build --locked --release -p retty-daemon --target "$target" \
        --config "target.$target.linker=\"rust-lld\""
    cp "$out/$target/release/retty-daemon" "$out/release/daemons/retty-daemon-linux-$arch"
done

# Embed the exact payloads just built. The desktop can then deploy even when
# copied on its own; the package also retains them as inspectable binaries.
RETTY_DAEMON_PAYLOAD_DIR=$(cd "$out/release/daemons" && pwd -P)
export RETTY_DAEMON_PAYLOAD_DIR
if [ "$os" = linux ] && [ -n "${RETTY_LINUX_SYSROOT:-}" ]; then
    cargo rustc --locked --release -p retty --bin retty -- \
        -L "native=$root/usr/lib/$triple" -L "native=$root/lib/$triple" \
        -C "link-arg=--sysroot=$root" -C "link-arg=-B$root/usr/lib/$triple/"
else
    cargo build --locked --release --workspace
fi

# Only include binaries from this build, even when the caller keeps private
# payloads for other hosts in the local development directory.
name="retty-$os-$cpu"
stage=$(mktemp -d "$out/release/.bundle.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$name/daemons" "$stage/$name/docs" "$stage/$name/daemon" "$stage/$name/net"
mkdir -p "$stage/$name/assets" "$stage/$name/licenses/JetBrainsMonoNLNerdFontMono"
cp assets/icon.svg assets/icon.png assets/brand.md assets/tray.svg assets/tray-18.png assets/tray-36.png "$stage/$name/assets/"
cp assets/fonts/Manrope-OFL.txt assets/Lucide-LICENSE.txt "$stage/$name/licenses/"
cp assets/fonts/OFL.txt assets/fonts/README.md "$stage/$name/licenses/JetBrainsMonoNLNerdFontMono/"
cp docs/design.md docs/progress.md "$stage/$name/docs/"
cp daemon/README.md "$stage/$name/daemon/"
cp net/README.md "$stage/$name/net/"
cp "$out/release/retty" "$out/release/retty-daemon" README.md "$stage/$name/"
for arch in x86_64 aarch64; do
    cp "$out/release/daemons/retty-daemon-linux-$arch" "$stage/$name/daemons/"
done
(
    cd "$stage"
    tar -czf "$name.tar.gz" "$name"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
    else
        shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256"
    fi
)
mv "$stage/$name.tar.gz" "$stage/$name.tar.gz.sha256" "$out/release/"
printf 'Packaged %s\n' "$out/release/$name.tar.gz"
