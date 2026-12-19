#!/bin/sh
# Produce a self-contained directory of server payloads beside the desktop client.
set -eu
cd "$(dirname "$0")/.."
out=${CARGO_TARGET_DIR:-target}
export CARGO_TARGET_DIR="$out"
case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) echo 'The Retty desktop requires Linux or macOS.' >&2; exit 1 ;;
esac
case "$(uname -m)" in
    arm64|aarch64) cpu=aarch64 ;;
    amd64|x86_64) cpu=x86_64 ;;
    *) echo "Unsupported desktop architecture: $(uname -m)" >&2; exit 1 ;;
esac
for tool in cargo rustc; do
    command -v "$tool" >/dev/null || { echo "Missing $tool. Install Rust with rustup first." >&2; exit 1; }
done
if [ "$os" = macos ]; then
    for tool in xcrun lipo sips iconutil plutil codesign; do
        command -v "$tool" >/dev/null || {
            echo "Missing $tool. Install Xcode Command Line Tools with xcode-select --install." >&2
            exit 1
        }
    done
    if ! xcrun --sdk macosx --show-sdk-path >/dev/null; then
        echo 'Cannot locate the macOS SDK. Check xcode-select -p or run xcode-select --install.' >&2
        exit 1
    fi
fi
# The Rust targets and bundled linker are explicit prerequisites on every host.
# In particular, macOS must not rely on rust-lld being present in PATH.
host=$(rustc -vV | sed -n 's/^host: //p')
sysroot=$(rustc --print sysroot)
rust_lld="$sysroot/lib/rustlib/$host/bin/rust-lld"
if [ ! -x "$rust_lld" ]; then
    echo "Rust's rust-lld was not found at $rust_lld." >&2
    echo 'Install a rustup toolchain that includes its bundled linker, then retry.' >&2
    exit 1
fi
for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
    libdir=$(rustc --print target-libdir --target "$target")
    if ! test -d "$libdir" || ! ls "$libdir"/libstd-*.rlib >/dev/null 2>&1; then
        if ! command -v rustup >/dev/null 2>&1; then
            echo "Install the Rust standard library for $target, or use rustup." >&2
            exit 1
        fi
        echo "Installing Rust target $target..."
        rustup target add "$target"
    fi
done

# Optional Debian-style sysroot for a lower Linux glibc requirement. Limit
# the override to the two native links. The server payloads stay static.
if [ "$os" = linux ] && [ -n "${RETTY_LINUX_SYSROOT:-}" ]; then
    root=$(cd "$RETTY_LINUX_SYSROOT" && pwd -P)
    triple="$cpu-linux-gnu"
    cargo rustc --locked --release -p retty-daemon --bin retty-daemon -- \
        -L "native=$root/usr/lib/$triple" -L "native=$root/lib/$triple" \
        -C "link-arg=--sysroot=$root" -C "link-arg=-B$root/usr/lib/$triple/"
    cargo rustc --locked --release -p retty-net-helper --bin retty-net-helper -- \
        -L "native=$root/usr/lib/$triple" -L "native=$root/lib/$triple" \
        -C "link-arg=--sysroot=$root" -C "link-arg=-B$root/usr/lib/$triple/"
else
    cargo build --locked --release -p retty-daemon
    if [ "$os" = linux ]; then
        cargo build --locked --release -p retty-net-helper
    fi
fi
mkdir -p "$out/release/daemons" "$out/release/helpers"
for arch in x86_64 aarch64; do
    target="$arch-unknown-linux-musl"
    linker_key=$(printf 'CARGO_TARGET_%s_LINKER' "$target" | tr '[:lower:]-' '[:upper:]_')
    env "$linker_key=$rust_lld" cargo build --locked --release -p retty-daemon -p retty-net-helper --target "$target"
    cp "$out/$target/release/retty-daemon" "$out/release/daemons/retty-daemon-linux-$arch"
    cp "$out/$target/release/retty-net-helper" "$out/release/helpers/retty-net-helper-linux-$arch"
    chmod 755 "$out/release/daemons/retty-daemon-linux-$arch" "$out/release/helpers/retty-net-helper-linux-$arch"
done

# Embed the exact payloads just built. The desktop can then deploy even when
# copied on its own; the package also retains them as inspectable binaries.
RETTY_DAEMON_PAYLOAD_DIR=$(cd "$out/release/daemons" && pwd -P)
RETTY_HELPER_PAYLOAD_DIR=$(cd "$out/release/helpers" && pwd -P)
export RETTY_DAEMON_PAYLOAD_DIR RETTY_HELPER_PAYLOAD_DIR
if [ "$os" = linux ] && [ -n "${RETTY_LINUX_SYSROOT:-}" ]; then
    cargo rustc --locked --release -p retty --bin retty -- \
        -L "native=$root/usr/lib/$triple" -L "native=$root/lib/$triple" \
        -C "link-arg=--sysroot=$root" -C "link-arg=-B$root/usr/lib/$triple/"
else
    cargo build --locked --release --workspace
fi

if [ "$os" = macos ]; then
    # LLVM lipo may append whitespace even for a single-architecture binary.
    arch=$(lipo -archs "$out/release/retty" | sed 's/[[:space:]]*$//')
    case "$arch" in
        arm64) cpu=aarch64 ;;
        x86_64) cpu=x86_64 ;;
        *) echo "Unexpected macOS executable architecture: $arch" >&2; exit 1 ;;
    esac
    if ! lipo "$out/release/retty-daemon" -verify_arch "$arch"; then
        echo "The bundled retty-daemon is missing the desktop architecture ($arch)." >&2
        exit 1
    fi
fi

# Only include binaries from this build, even when the caller keeps private
# payloads for other hosts in the local development directory.
name="retty-$os-$cpu"
stage=$(mktemp -d "$out/release/.bundle.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$name/daemons" "$stage/$name/helpers" "$stage/$name/docs" "$stage/$name/daemon" "$stage/$name/net"
mkdir -p "$stage/$name/assets" "$stage/$name/licenses/JetBrainsMonoNLNerdFontMono"
cp assets/icon.svg assets/icon.png assets/brand.md assets/tray.svg assets/tray-18.png assets/tray-36.png "$stage/$name/assets/"
cp vt/LICENSE-APACHE.txt "$stage/$name/licenses/alacritty_terminal-LICENSE-APACHE.txt"
cp assets/fonts/Manrope-OFL.txt assets/Lucide-LICENSE.txt "$stage/$name/licenses/"
cp assets/fonts/OFL.txt assets/fonts/README.md "$stage/$name/licenses/JetBrainsMonoNLNerdFontMono/"
cp docs/design.md docs/progress.md docs/terminal-compatibility.md "$stage/$name/docs/"
cp -R docs/screenshots "$stage/$name/docs/"
cp daemon/README.md "$stage/$name/daemon/"
cp net/README.md "$stage/$name/net/"
cp "$out/release/retty" "$out/release/retty-daemon" README.md "$stage/$name/"
if [ "$os" = linux ]; then
    cp "$out/release/retty-net-helper" "$stage/$name/"
    chmod 755 "$stage/$name/retty-net-helper"
fi
for arch in x86_64 aarch64; do
    cp "$out/release/daemons/retty-daemon-linux-$arch" "$stage/$name/daemons/"
    cp "$out/release/helpers/retty-net-helper-linux-$arch" "$stage/$name/helpers/"
    chmod 755 "$stage/$name/daemons/retty-daemon-linux-$arch" "$stage/$name/helpers/retty-net-helper-linux-$arch"
done

# A real macOS application bundle supplies the Dock icon, bundle identity and
# launch metadata expected by Finder. Keep the standalone binary beside it for
# shell-based development and automation.
if [ "$os" = macos ]; then
    app="$stage/$name/Retty.app"
    iconset="$stage/retty.iconset"
    version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml | head -n 1)
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$iconset"
    cp "$out/release/retty" "$app/Contents/MacOS/retty"
    cp "$out/release/retty-daemon" "$app/Contents/MacOS/retty-daemon"
    # Apple's iconset names describe the logical size and use @2x for retina.
    icon_size() {
        sips -s format png -z "$1" "$1" assets/icon-macos.png --out "$iconset/$2" >/dev/null
    }
    icon_size 16 icon_16x16.png
    icon_size 32 icon_16x16@2x.png
    cp "$iconset/icon_16x16@2x.png" "$iconset/icon_32x32.png"
    icon_size 64 icon_32x32@2x.png
    icon_size 128 icon_128x128.png
    icon_size 256 icon_128x128@2x.png
    cp "$iconset/icon_128x128@2x.png" "$iconset/icon_256x256.png"
    icon_size 512 icon_256x256@2x.png
    cp "$iconset/icon_256x256@2x.png" "$iconset/icon_512x512.png"
    cp assets/icon-macos.png "$iconset/icon_512x512@2x.png"
    iconutil -c icns "$iconset" -o "$app/Contents/Resources/retty.icns"
    rm -rf "$iconset"
    cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>retty</string>
  <key>CFBundleIconFile</key><string>retty.icns</string>
  <key>CFBundleIdentifier</key><string>dev.retty.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Retty</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
    plutil -lint "$app/Contents/Info.plist"
    # Sign the nested executable before sealing the app. The default ad hoc
    # signature supports local builds and doesn't require a developer account.
    codesign --force --sign - "$app/Contents/MacOS/retty-daemon"
    codesign --force --sign - "$app"
    codesign --verify --deep --strict "$app"
    # Exercise both signed entry points before replacing a working application.
    client_version=$("$app/Contents/MacOS/retty" --version)
    daemon_version=$("$app/Contents/MacOS/retty-daemon" --version)
    expected=$(printf 'retty %s\ndaemon %s' "$version" "$daemon_version")
    if [ -z "$daemon_version" ] || [ "$client_version" != "$expected" ]; then
        echo 'The signed app and daemon do not match this build.' >&2
        exit 1
    fi
fi
(
    cd "$stage"
    tar -czf "$name.tar.gz" "$name"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
    else
        shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256"
    fi
)
if [ "$os" = macos ]; then
    if [ -e "$out/release/Retty.app" ]; then
        mv "$out/release/Retty.app" "$stage/previous.app"
    fi
    mv "$app" "$out/release/Retty.app"
fi
mv "$stage/$name.tar.gz" "$stage/$name.tar.gz.sha256" "$out/release/"
printf 'Packaged %s\n' "$out/release/$name.tar.gz"
