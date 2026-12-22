#!/usr/bin/env bash
# Zero-cost macOS installer and in-place updater for Retty.
#
# Installs or updates `/Applications/Retty.app` (or `~/Applications/Retty.app`
# when `/Applications` is not writable) directly from official GitHub Releases
# with strict SHA-256 verification and without attaching browser
# `com.apple.quarantine` attributes.
#
# Usage:
#   curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash
#   bash scripts/install-macos.sh [--version vX.Y.Z] [--app-dir DIR]
#                                 [--bin-dir DIR] [--no-cli-link]
#                                 [--force] [--dry-run] [--uninstall]
set -euo pipefail

REPO="cyber-fishing/retty"
API_BASE="${RETTY_GITHUB_API_BASE:-https://api.github.com}"
DOWNLOAD_BASE="${RETTY_RELEASE_DOWNLOAD_BASE:-https://github.com/${REPO}/releases/download}"

VERSION=""
APP_DIR=""
BIN_DIR=""
LINK_CLI=1
FORCE=0
DRY_RUN=0
UNINSTALL=0

usage() {
  cat <<'EOF'
Retty zero-cost macOS installer & updater

Usage:
  install-macos.sh [OPTIONS]

Options:
  --version <TAG>   Install a specific stable release tag (e.g. v1.4.0). Default: latest.
  --app-dir <DIR>   Target Applications directory (default: /Applications, fallback ~/Applications).
  --bin-dir <DIR>   Directory for `retty` CLI symlink (default: /usr/local/bin if writable, else ~/.local/bin).
  --no-cli-link     Do not create or update the `retty` CLI symlink.
  --force           Reinstall even when the installed version already matches.
  --dry-run         Resolve target version, URL, and paths without writing anything.
  --uninstall       Remove Retty.app and the managed `retty` CLI symlink (never touches sessions or settings).
  -h, --help        Show this help text.
EOF
}

die() {
  printf 'retty-install: %s\n' "$*" >&2
  exit 1
}

info() {
  printf '==> %s\n' "$*"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || die "--version requires a tag like v1.4.0"
      VERSION="$2"
      shift 2
      ;;
    --app-dir)
      [[ $# -ge 2 ]] || die "--app-dir requires a directory path"
      APP_DIR="$2"
      shift 2
      ;;
    --bin-dir)
      [[ $# -ge 2 ]] || die "--bin-dir requires a directory path"
      BIN_DIR="$2"
      shift 2
      ;;
    --no-cli-link)
      LINK_CLI=0
      shift
      ;;
    --force)
      FORCE=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --uninstall)
      UNINSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1 (try --help)"
      ;;
  esac
done

OS_NAME="${RETTY_INSTALL_OS:-$(uname -s)}"
ARCH_NAME="${RETTY_INSTALL_ARCH:-$(uname -m)}"
if [[ "${OS_NAME}" != "Darwin" ]]; then
  die "this script is for macOS only (detected ${OS_NAME})"
fi

case "${ARCH_NAME}" in
  arm64|aarch64) DMG_ARCH="arm64" ;;
  x86_64) DMG_ARCH="x86_64" ;;
  *) die "unsupported macOS architecture: ${ARCH_NAME}" ;;
esac

if [[ -z "${APP_DIR}" ]]; then
  if [[ -d "/Applications" && -w "/Applications" ]]; then
    APP_DIR="/Applications"
  else
    APP_DIR="${HOME}/Applications"
  fi
fi

if [[ -z "${BIN_DIR}" ]]; then
  if [[ -d "/usr/local/bin" && -w "/usr/local/bin" ]]; then
    BIN_DIR="/usr/local/bin"
  else
    BIN_DIR="${HOME}/.local/bin"
  fi
fi

APP_PATH="${APP_DIR%/}/Retty.app"
CLI_TARGET="${APP_PATH}/Contents/MacOS/retty"
CLI_LINK="${BIN_DIR%/}/retty"

if [[ "${UNINSTALL}" -eq 1 ]]; then
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    info "[dry-run] would remove ${APP_PATH} and symlink ${CLI_LINK} (if pointing to Retty.app)"
    exit 0
  fi
  if [[ -L "${CLI_LINK}" ]]; then
    link_dest="$(readlink "${CLI_LINK}" || true)"
    if [[ "${link_dest}" == *"Retty.app/Contents/MacOS/retty" ]]; then
      rm -f "${CLI_LINK}"
      info "Removed CLI symlink ${CLI_LINK}"
    fi
  fi
  if [[ -d "${APP_PATH}" ]]; then
    rm -rf "${APP_PATH}"
    info "Removed ${APP_PATH}"
  else
    info "No app found at ${APP_PATH}"
  fi
  info "Settings, scratchpads, inbox files, and running daemons were not modified."
  exit 0
fi

if [[ -n "${VERSION}" ]]; then
  [[ "${VERSION}" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "invalid version tag: ${VERSION} (expected vMAJOR.MINOR.PATCH)"
  RELEASE_API="${API_BASE%/}/repos/${REPO}/releases/tags/${VERSION}"
else
  RELEASE_API="${API_BASE%/}/repos/${REPO}/releases/latest"
fi

read_installed_version() {
  local plist="${APP_PATH}/Contents/Info.plist"
  [[ -f "${plist}" ]] || return 1
  if command -v plutil >/dev/null 2>&1; then
    plutil -extract CFBundleShortVersionString raw "${plist}" 2>/dev/null || return 1
  else
    python3 -I -c '
import plistlib, sys
with open(sys.argv[1], "rb") as f:
    print(plistlib.load(f).get("CFBundleShortVersionString", ""))
' "${plist}" 2>/dev/null || return 1
  fi
}

is_gui_running() {
  # Allow background `retty --daemon` processes to keep persistent shells alive during updates.
  pgrep -fl "Retty\.app/Contents/MacOS/retty" 2>/dev/null | grep -vq -- "--daemon"
}

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/retty-install.XXXXXX")"
MOUNT_DIR="${TMP_DIR}/mount"
MOUNTED=0
cleanup() {
  if [[ "${MOUNTED}" -eq 1 ]]; then
    hdiutil detach "${MOUNT_DIR}" -quiet 2>/dev/null || hdiutil detach "${MOUNT_DIR}" -force -quiet 2>/dev/null || true
  fi
  rm -rf "${TMP_DIR}"
}
trap cleanup EXIT

info "Checking Retty release metadata (${VERSION:-latest})..."
META_JSON="${TMP_DIR}/release.json"
curl -fsSL \
  --proto '=https' \
  --max-time 30 \
  -H "Accept: application/vnd.github+json" \
  -H "User-Agent: retty-macos-installer" \
  "${RELEASE_API}" \
  -o "${META_JSON}"

PARSED="$(python3 -I - "${META_JSON}" "${DMG_ARCH}" "${DOWNLOAD_BASE}" <<'PY'
import json, re, sys

meta_path, arch, download_base = sys.argv[1], sys.argv[2], sys.argv[3].rstrip("/")
with open(meta_path, "r", encoding="utf-8") as f:
    data = json.load(f)

if data.get("draft") or data.get("prerelease"):
    sys.exit("refusing to install a draft or prerelease build")

tag = data.get("tag_name", "")
if not re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", tag):
    sys.exit(f"unexpected release tag: {tag!r}")

ver = tag[1:]
dmg_name = f"Retty-{ver}-{arch}.dmg"
sha_name = f"{dmg_name}.sha256"
expected_prefix = f"{download_base}/{tag}/"

assets = {a.get("name"): a for a in data.get("assets", []) if isinstance(a, dict)}
dmg = assets.get(dmg_name)
sha = assets.get(sha_name)
if not dmg or not sha:
    sys.exit(f"release {tag} is missing {dmg_name} or {sha_name}")

dmg_url = dmg.get("browser_download_url", "")
sha_url = sha.get("browser_download_url", "")
if dmg_url != expected_prefix + dmg_name or sha_url != expected_prefix + sha_name:
    sys.exit("release asset URL did not match expected GitHub Releases path")

api_digest = dmg.get("digest") or ""
if api_digest.startswith("sha256:"):
    api_digest = api_digest[len("sha256:"):].lower()
else:
    api_digest = ""

print(f"{tag}\t{ver}\t{dmg_name}\t{dmg_url}\t{sha_url}\t{api_digest}")
PY
)"

IFS=$'\t' read -r TAG VER DMG_NAME DMG_URL SHA_URL API_DIGEST <<< "${PARSED}"
INSTALLED_VER="$(read_installed_version || true)"

if [[ -n "${INSTALLED_VER}" && "${INSTALLED_VER}" == "${VER}" && "${FORCE}" -eq 0 ]]; then
  info "Retty v${VER} is already installed at ${APP_PATH}. Use --force to reinstall."
  exit 0
fi

if [[ "${DRY_RUN}" -eq 1 ]]; then
  cat <<EOF
[dry-run] target:    Retty v${VER} (${TAG}, ${DMG_ARCH})
[dry-run] current:   ${INSTALLED_VER:-not installed}
[dry-run] app_path:  ${APP_PATH}
[dry-run] cli_link:  $(if [[ "${LINK_CLI}" -eq 1 ]]; then echo "${CLI_LINK} -> ${CLI_TARGET}"; else echo "disabled"; fi)
[dry-run] dmg_url:   ${DMG_URL}
[dry-run] sha_url:   ${SHA_URL}
EOF
  exit 0
fi

if [[ -z "${RETTY_INSTALL_SKIP_RUNNING_CHECK:-}" ]] && is_gui_running; then
  die "Retty desktop window is currently running. Quit Retty (Cmd+Q) and re-run (background daemons and persistent shells stay alive)."
fi

DMG_FILE="${TMP_DIR}/${DMG_NAME}"
SHA_FILE="${TMP_DIR}/${DMG_NAME}.sha256"

info "Downloading ${DMG_NAME} (v${VER})..."
curl -fL --proto '=https' --retry 2 --max-time 600 "${DMG_URL}" -o "${DMG_FILE}"
curl -fL --proto '=https' --retry 2 --max-time 60 "${SHA_URL}" -o "${SHA_FILE}"

info "Verifying SHA-256 integrity..."
EXPECTED_SHA="$(awk -v name="${DMG_NAME}" '
  NF == 2 && $2 == name && $1 ~ /^[0-9a-fA-F]{64}$/ { print tolower($1); exit }
' "${SHA_FILE}")"
[[ -n "${EXPECTED_SHA}" ]] || die "invalid SHA-256 sidecar format in ${SHA_FILE}"

if [[ -n "${API_DIGEST}" && "${API_DIGEST}" != "${EXPECTED_SHA}" ]]; then
  die "GitHub API digest (${API_DIGEST}) disagrees with sidecar (${EXPECTED_SHA})"
fi

if command -v shasum >/dev/null 2>&1; then
  ACTUAL_SHA="$(shasum -a 256 "${DMG_FILE}" | awk '{print tolower($1)}')"
else
  ACTUAL_SHA="$(sha256sum "${DMG_FILE}" | awk '{print tolower($1)}')"
fi

if [[ "${ACTUAL_SHA}" != "${EXPECTED_SHA}" ]]; then
  die "SHA-256 mismatch! expected=${EXPECTED_SHA} actual=${ACTUAL_SHA}"
fi
info "SHA-256 verified: ${ACTUAL_SHA}"

info "Mounting disk image..."
mkdir -p "${MOUNT_DIR}" "${APP_DIR}"
hdiutil attach "${DMG_FILE}" -nobrowse -readonly -mountpoint "${MOUNT_DIR}" -quiet
MOUNTED=1

MOUNTED_APP="${MOUNT_DIR}/Retty.app"
[[ -d "${MOUNTED_APP}" ]] || die "mounted DMG does not contain Retty.app"

if command -v codesign >/dev/null 2>&1; then
  info "Verifying application bundle signature..."
  codesign --verify --deep --strict "${MOUNTED_APP}"
fi

STAGE_APP="${APP_DIR%/}/.Retty.app.installing.$$"
BACKUP_APP="${APP_DIR%/}/.Retty.app.backup.$$"
rm -rf "${STAGE_APP}" "${BACKUP_APP}"

info "Installing Retty v${VER} to ${APP_PATH}..."
ditto "${MOUNTED_APP}" "${STAGE_APP}"
if command -v xattr >/dev/null 2>&1; then
  xattr -dr com.apple.quarantine "${STAGE_APP}" 2>/dev/null || true
fi

if [[ -e "${APP_PATH}" ]]; then
  mv "${APP_PATH}" "${BACKUP_APP}"
fi
if ! mv "${STAGE_APP}" "${APP_PATH}"; then
  [[ -e "${BACKUP_APP}" ]] && mv "${BACKUP_APP}" "${APP_PATH}"
  die "failed to move staged app into ${APP_PATH}"
fi
rm -rf "${BACKUP_APP}"

if [[ "${LINK_CLI}" -eq 1 ]]; then
  mkdir -p "${BIN_DIR}"
  if [[ -e "${CLI_LINK}" && ! -L "${CLI_LINK}" ]]; then
    info "Skipped CLI symlink: ${CLI_LINK} exists and is not a symlink."
  else
    ln -sfn "${CLI_TARGET}" "${CLI_LINK}"
    info "Linked CLI: ${CLI_LINK} -> ${CLI_TARGET}"
  fi
fi

if [[ -n "${INSTALLED_VER}" ]]; then
  info "Updated Retty: v${INSTALLED_VER} -> v${VER}"
else
  info "Installed Retty v${VER} at ${APP_PATH}"
fi

if [[ "${LINK_CLI}" -eq 1 ]] && [[ ":${PATH}:" != *":${BIN_DIR%/}:"* ]]; then
  printf 'Note: add %s to your PATH to run `retty` from any terminal.\n' "${BIN_DIR}"
fi
printf 'Launch Retty from Applications, Spotlight, or run: open -a "%s"\n' "${APP_PATH}"
