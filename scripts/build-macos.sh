#!/bin/sh
# Build the native app with the same embedded Linux daemons as ./run.sh.
set -eu
cd "$(dirname "$0")/.."

usage() {
    printf '%s\n' \
        'Usage: ./scripts/build-macos.sh [--dmg]' \
        'Build Retty.app and the release archive in target/release.' \
        '  --dmg   Also create a drag-to-install disk image and SHA-256 checksum.' \
        'Set CARGO_TARGET_DIR to change the output directory.'
}

if [ "$#" -gt 1 ]; then usage >&2; exit 2; fi
case "${1:-}" in
    '') dmg=no ;;
    --dmg) dmg=yes ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac
if [ "$(uname -s)" != Darwin ]; then
    echo 'Run scripts/build-macos.sh on a Mac with Xcode Command Line Tools installed.' >&2
    exit 2
fi
if [ "$dmg" = yes ]; then
    for tool in hdiutil ditto shasum; do
        command -v "$tool" >/dev/null || { echo "Missing macOS tool: $tool" >&2; exit 1; }
    done
fi

./scripts/bundle.sh
release=${CARGO_TARGET_DIR:-target}/release
app="$release/Retty.app"
printf 'Built %s\n' "$app"
if [ "$dmg" = no ]; then exit 0; fi

# Use the built executable's architecture, which may differ from the shell
# when an Intel toolchain runs under Rosetta.
arch=$(lipo -archs "$app/Contents/MacOS/retty" | sed 's/[[:space:]]*$//')
version=$("$app/Contents/MacOS/retty" --version | sed -n 's/^retty //p')
image="Retty-$version-$arch.dmg"
stage=$(mktemp -d "$release/.dmg.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/volume"
ditto "$app" "$stage/volume/Retty.app"
ln -s /Applications "$stage/volume/Applications"
codesign --verify --deep --strict "$stage/volume/Retty.app"
volume_mb=$(du -sm "$stage/volume" | awk '{print $1}')
dmg_mb=$((volume_mb * 2 + 64))
hdiutil create -volname Retty -srcfolder "$stage/volume" -size "${dmg_mb}m" -format UDZO "$stage/$image"
# macOS DiskArbitration/Spotlight can briefly hold a newly created DMG on CI runners.
attempt=1
until hdiutil verify "$stage/$image"; do
    if [ "$attempt" -ge 5 ]; then
        exit 1
    fi
    attempt=$((attempt + 1))
    sleep 2
done
(
    cd "$stage"
    shasum -a 256 "$image" > "$image.sha256"
)
mv "$stage/$image" "$stage/$image.sha256" "$release/"
printf 'Packaged %s/%s\n' "$release" "$image"
