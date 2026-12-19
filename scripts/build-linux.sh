#!/bin/sh
# Package the same release that ./run.sh launches. No root access is needed.
set -eu
umask 022
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Linux ]; then
    echo 'Run scripts/build-linux.sh on Linux.' >&2
    exit 2
fi
case "$(uname -m)" in
    x86_64|amd64) arch=amd64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) echo 'Expected an x86_64 or ARM64 host.' >&2; exit 2 ;;
esac
for tool in dpkg-deb dpkg-shlibdeps desktop-file-validate; do
    command -v "$tool" >/dev/null || {
        echo "Missing $tool. Install dpkg-dev and desktop-file-utils." >&2
        exit 1
    }
done

./scripts/bundle.sh
out=${CARGO_TARGET_DIR:-target}/release
version=$("$out/retty" --version | sed -n 's/^retty //p')
dpkg --validate-version "$version"
name="retty_${version}_${arch}.deb"
stage=$(mktemp -d "$out/.debian.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
root="$stage/debian/retty"
app="$root/usr/lib/retty"
mkdir -p "$root/DEBIAN" "$root/usr/bin" "$app/daemons" "$app/helpers" "$root/usr/share/doc/retty"
chmod 755 "$root/DEBIAN"
for bin in retty retty-daemon retty-net-helper; do
    install -m755 "$out/$bin" "$app/$bin"
    ln -s "../lib/retty/$bin" "$root/usr/bin/$bin"
done
for cpu in x86_64 aarch64; do
    install -m755 "$out/daemons/retty-daemon-linux-$cpu" "$app/daemons/"
    install -m755 "$out/helpers/retty-net-helper-linux-$cpu" "$app/helpers/"
done
install -Dm644 assets/icon.svg "$root/usr/share/icons/hicolor/scalable/apps/retty.svg"
install -Dm644 assets/icon.png "$root/usr/share/icons/hicolor/512x512/apps/retty.png"
install -Dm644 scripts/linux/retty.desktop "$root/usr/share/applications/retty.desktop"
desktop-file-validate "$root/usr/share/applications/retty.desktop"
install -m644 README.md assets/Lucide-LICENSE.txt assets/fonts/Manrope-OFL.txt "$root/usr/share/doc/retty/"
install -m644 assets/fonts/OFL.txt "$root/usr/share/doc/retty/JetBrainsMono-OFL.txt"

# Resolve libc and other linked libraries from the actual target binaries.
# Rune also loads the system windowing and graphics libraries at runtime.
(
    cd "$stage"
    printf 'Source: retty\n\nPackage: retty\nArchitecture: %s\n' "$arch" > debian/control
    dpkg-shlibdeps -O -edebian/retty/usr/lib/retty/retty -edebian/retty/usr/lib/retty/retty-daemon -edebian/retty/usr/lib/retty/retty-net-helper > deps
)
deps=$(sed -n 's/^shlibs:Depends=//p' "$stage/deps")
test -n "$deps"
cat > "$root/DEBIAN/control" <<EOF
Package: retty
Version: $version
Section: utils
Priority: optional
Architecture: $arch
Maintainer: Retty contributors <noreply@github.com>
Homepage: https://github.com/cyber-fishing/retty
Installed-Size: $(du -sk "$root/usr" | awk '{print $1}')
Depends: $deps, openssh-client, libxkbcommon0, libfontconfig1, libx11-6, libwayland-client0, libvulkan1
Recommends: xdg-utils, mesa-vulkan-drivers, rsync
Description: Native terminal with SSH session hosting
 Retty provides persistent terminals, split panes and file transfers.
EOF
dpkg-deb --build --root-owner-group -Zxz -z4 "$root" "$stage/$name"
(cd "$stage" && sha256sum "$name" > "$name.sha256")
mv "$stage/$name" "$stage/$name.sha256" "$out/"
printf 'Packaged %s/%s\n' "$out" "$name"
