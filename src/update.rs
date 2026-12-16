//! Self-contained desktop application updater backed by GitHub Releases.
//!
//! Checks `releases/latest`, selects the matching archive or installer for the
//! running platform and installation layout, verifies the companion SHA-256
//! checksum in pure Rust before touching any installed file, and applies
//! atomic in-place updates (with backup rollback) where writable.

use std::cmp::Ordering;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::terminal::{SharedWaker, wake};

pub const RELEASES_PAGE: &str = "https://github.com/cyber-fishing/retty/releases";
const DEFAULT_LATEST_API: &str = "https://api.github.com/repos/cyber-fishing/retty/releases/latest";
const UPDATE_API_ENV: &str = "RETTY_UPDATE_API_URL";

const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(5);
const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_JSON_BYTES: usize = 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 16 * 1024;
const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;
const CHECK_TIMEOUT_SECS: &str = "25";
const DOWNLOAD_TIMEOUT_SECS: &str = "300";

const ALLOWED_GITHUB_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

// ---- SemVer ------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("CARGO_PKG_VERSION is valid semver")
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        let without_build = trimmed.split('+').next()?;
        let (core, pre) = match without_build.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_owned())),
            Some(_) => return None,
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ai = a.split('.');
    let mut bi = b.split('.');
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(xn), Ok(yn)) => xn.cmp(&yn),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

// ---- Platform & install layout -----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacosArm64,
    MacosX86_64,
    LinuxX86_64,
    LinuxArm64,
    WindowsX86_64,
}

impl Platform {
    pub fn current() -> Option<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => Some(Self::MacosArm64),
            ("macos", "x86_64") => Some(Self::MacosX86_64),
            ("linux", "x86_64") => Some(Self::LinuxX86_64),
            ("linux", "aarch64") => Some(Self::LinuxArm64),
            ("windows", "x86_64") => Some(Self::WindowsX86_64),
            _ => None,
        }
    }

    pub fn portable_asset_name(self, version: &Version) -> String {
        match self {
            Self::MacosArm64 => "retty-macos-aarch64.tar.gz".into(),
            Self::MacosX86_64 => "retty-macos-x86_64.tar.gz".into(),
            Self::LinuxX86_64 => "retty-linux-x86_64.tar.gz".into(),
            Self::LinuxArm64 => "retty-linux-aarch64.tar.gz".into(),
            Self::WindowsX86_64 => format!("Retty-{version}-windows-x86_64.zip"),
        }
    }

    pub fn installer_asset_name(self, version: &Version) -> String {
        match self {
            Self::MacosArm64 => format!("Retty-{version}-arm64.dmg"),
            Self::MacosX86_64 => format!("Retty-{version}-x86_64.dmg"),
            Self::LinuxX86_64 => format!("retty_{version}_amd64.deb"),
            Self::LinuxArm64 => format!("retty_{version}_arm64.deb"),
            Self::WindowsX86_64 => format!("Retty-{version}-windows-x86_64.msi"),
        }
    }

    pub fn archive_root_name(self) -> &'static str {
        match self {
            Self::MacosArm64 => "retty-macos-aarch64",
            Self::MacosX86_64 => "retty-macos-x86_64",
            Self::LinuxX86_64 => "retty-linux-x86_64",
            Self::LinuxArm64 => "retty-linux-aarch64",
            Self::WindowsX86_64 => "Retty",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallMode {
    /// Writable macOS `Retty.app` bundle: atomic bundle swap + relaunch.
    MacAppBundle { app_dir: PathBuf },
    /// Non-writable macOS `Retty.app`: download verified DMG for manual drag-install.
    MacAppReadOnly,
    /// Debian/APT-managed Linux install under `/usr`: download verified DEB and show command.
    DebianPackage,
    /// User-writable Unix portable directory: atomic binary/payload swap + relaunch.
    UnixPortable { dir: PathBuf },
    /// Per-user Windows MSI installation under `%LOCALAPPDATA%\Programs\Retty`.
    WindowsMsi,
    /// User-writable Windows portable ZIP directory: swap on exit + relaunch.
    WindowsPortable { dir: PathBuf },
    /// Non-writable fallback: download verified archive/installer for manual installation.
    ReadOnlyManual,
}

impl InstallMode {
    pub fn can_self_replace(&self) -> bool {
        matches!(
            self,
            Self::MacAppBundle { .. }
                | Self::UnixPortable { .. }
                | Self::WindowsMsi
                | Self::WindowsPortable { .. }
        )
    }

    pub fn prefers_installer_asset(&self) -> bool {
        matches!(
            self,
            Self::MacAppReadOnly | Self::DebianPackage | Self::WindowsMsi
        )
    }

    pub fn detect() -> Self {
        let Ok(exe) = std::env::current_exe() else {
            return Self::ReadOnlyManual;
        };
        let resolved = fs::canonicalize(&exe).unwrap_or(exe);
        let os = std::env::consts::OS;
        let dpkg_managed = os == "linux" && is_dpkg_managed_linux(&resolved);
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        detect_install_mode(
            os,
            &resolved,
            dpkg_managed,
            local_app_data.as_deref(),
            dir_is_writable,
        )
    }
}

fn detect_install_mode(
    os: &str,
    exe: &Path,
    dpkg_managed: bool,
    local_app_data: Option<&Path>,
    writable: impl Fn(&Path) -> bool,
) -> InstallMode {
    match os {
        "macos" => {
            if let Some(app_dir) = mac_app_bundle_root(exe) {
                if app_dir.parent().is_some_and(&writable) {
                    return InstallMode::MacAppBundle { app_dir };
                }
                return InstallMode::MacAppReadOnly;
            }
            if let Some(dir) = exe.parent()
                && writable(dir)
            {
                return InstallMode::UnixPortable {
                    dir: dir.to_path_buf(),
                };
            }
            InstallMode::ReadOnlyManual
        }
        "linux" => {
            if dpkg_managed
                || exe.starts_with("/usr/lib/retty")
                || exe.starts_with("/usr/bin/retty")
            {
                return InstallMode::DebianPackage;
            }
            if let Some(dir) = exe.parent()
                && writable(dir)
            {
                return InstallMode::UnixPortable {
                    dir: dir.to_path_buf(),
                };
            }
            InstallMode::ReadOnlyManual
        }
        "windows" => {
            if let Some(base) = local_app_data {
                let msi_dir = base.join("Programs").join("Retty");
                if paths_equal_case_insensitive(exe.parent(), Some(&msi_dir)) {
                    return InstallMode::WindowsMsi;
                }
            }
            if let Some(dir) = exe.parent()
                && writable(dir)
            {
                return InstallMode::WindowsPortable {
                    dir: dir.to_path_buf(),
                };
            }
            InstallMode::ReadOnlyManual
        }
        _ => InstallMode::ReadOnlyManual,
    }
}

fn paths_equal_case_insensitive(a: Option<&Path>, b: Option<&Path>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

fn mac_app_bundle_root(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app = contents.parent()?;
    if app.extension()?.to_str()? != "app" {
        return None;
    }
    Some(app.to_path_buf())
}

fn is_dpkg_managed_linux(exe: &Path) -> bool {
    if !exe.starts_with("/usr/") {
        return false;
    }
    Command::new("dpkg-query")
        .args(["-W", "-f=${Status}", "retty"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout).contains("install ok installed")
        })
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".retty-write-probe-{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

// ---- Release model & parsing -------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub checksum_url: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: Version,
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub asset: Option<ReleaseAsset>,
    pub install_mode: InstallMode,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn parse_release(
    json: &[u8],
    current: &Version,
    platform: Option<Platform>,
    install_mode: InstallMode,
    allowed_origin: Option<&str>,
) -> Result<Option<AvailableUpdate>, String> {
    let release: GithubRelease =
        serde_json::from_slice(json).map_err(|e| format!("invalid release metadata: {e}"))?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let version = Version::parse(&release.tag_name)
        .ok_or_else(|| format!("invalid release version: {}", release.tag_name))?;
    if version <= *current {
        return Ok(None);
    }

    let html_url = if validate_url(&release.html_url, allowed_origin).is_ok() {
        release.html_url
    } else {
        RELEASES_PAGE.to_owned()
    };

    let asset = platform.and_then(|plat| {
        select_asset(
            &release.assets,
            plat,
            &version,
            &install_mode,
            allowed_origin,
        )
    });

    let notes = release
        .body
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join("\n");

    Ok(Some(AvailableUpdate {
        version,
        tag: release.tag_name,
        html_url,
        notes,
        asset,
        install_mode,
    }))
}

fn select_asset(
    assets: &[GithubAsset],
    platform: Platform,
    version: &Version,
    mode: &InstallMode,
    allowed_origin: Option<&str>,
) -> Option<ReleaseAsset> {
    let primary_name = if mode.prefers_installer_asset() {
        platform.installer_asset_name(version)
    } else {
        platform.portable_asset_name(version)
    };
    let fallback_name = if mode.prefers_installer_asset() {
        platform.portable_asset_name(version)
    } else {
        platform.installer_asset_name(version)
    };

    for candidate in [primary_name, fallback_name] {
        let Some(asset) = assets.iter().find(|a| a.name == candidate) else {
            continue;
        };
        if validate_url(&asset.browser_download_url, allowed_origin).is_err() {
            continue;
        }
        let checksum_name = format!("{}.sha256", asset.name);
        let checksum = assets
            .iter()
            .find(|a| a.name == checksum_name)
            .or_else(|| assets.iter().find(|a| a.name == "SHA256SUMS.txt"))?;
        if validate_url(&checksum.browser_download_url, allowed_origin).is_err() {
            continue;
        }
        if asset.size > MAX_PACKAGE_BYTES {
            continue;
        }
        return Some(ReleaseAsset {
            name: asset.name.clone(),
            download_url: asset.browser_download_url.clone(),
            checksum_url: checksum.browser_download_url.clone(),
            size: asset.size,
        });
    }
    None
}

// ---- URL & SHA-256 verification ----------------------------------------------------------

fn url_origin(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split('/').next()?;
    if authority.is_empty() {
        return None;
    }
    let end = scheme.len() + 3 + authority.len();
    Some(&url[..end])
}

fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost")
}

fn validate_url(url: &str, allowed_origin: Option<&str>) -> Result<(), String> {
    if url.is_empty()
        || url
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("invalid update URL".into());
    }
    if let Some(origin) = allowed_origin
        && url_origin(url) == Some(origin)
        && (url.starts_with("https://") || is_loopback_http(url))
    {
        return Ok(());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("update URL must use HTTPS".into());
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    if ALLOWED_GITHUB_HOSTS.contains(&host) {
        Ok(())
    } else {
        Err(format!("untrusted update host: {host}"))
    }
}

pub fn parse_sha256_for_asset(content: &str, asset_name: &str) -> Result<String, String> {
    let mut single_hash = None;
    let mut lines = 0usize;
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        lines += 1;
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        if !is_sha256_hex(hash) {
            continue;
        }
        let lower = hash.to_ascii_lowercase();
        if let Some(file_col) = parts.next() {
            let name = file_col
                .trim_start_matches('*')
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(file_col);
            if name == asset_name {
                return Ok(lower);
            }
        } else {
            single_hash = Some(lower);
        }
    }
    if lines == 1
        && let Some(hash) = single_hash
    {
        return Ok(hash);
    }
    Err(format!("missing SHA-256 checksum for {asset_name}"))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn file_sha256(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

// ---- Transport (OS curl) -----------------------------------------------------------------

fn curl_program() -> &'static str {
    if cfg!(target_os = "macos") {
        "/usr/bin/curl"
    } else if cfg!(windows) {
        "curl.exe"
    } else {
        "curl"
    }
}

fn curl_command(url: &str, allowed_origin: Option<&str>) -> Result<Command, String> {
    validate_url(url, allowed_origin)?;
    let mut cmd = Command::new(curl_program());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let proto = if is_loopback_http(url) && allowed_origin.is_some() {
        "=http,https"
    } else {
        "=https"
    };
    cmd.args([
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        proto,
        "--connect-timeout",
        "15",
        "--user-agent",
        concat!("Retty/", env!("CARGO_PKG_VERSION")),
    ]);
    Ok(cmd)
}

enum HttpFetch {
    Ok(Vec<u8>),
    NotFound,
    HttpError(u16),
}

fn fetch_bytes(
    url: &str,
    accept: Option<&str>,
    max_bytes: usize,
    allowed_origin: Option<&str>,
) -> Result<HttpFetch, String> {
    let mut cmd = curl_command(url, allowed_origin)?;
    cmd.args([
        "--max-time",
        CHECK_TIMEOUT_SECS,
        "--max-filesize",
        &max_bytes.to_string(),
        "--write-out",
        "\n%{http_code}",
    ]);
    if let Some(accept) = accept {
        cmd.args(["--header", accept]);
    }
    cmd.arg("--").arg(url);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run {}: {e}", curl_program()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            format!("network request failed (exit {})", output.status)
        } else {
            detail
        });
    }
    let stdout = output.stdout;
    let Some(split) = stdout.iter().rposition(|&b| b == b'\n') else {
        return Err("unexpected HTTP response format".into());
    };
    let status_str = std::str::from_utf8(&stdout[split + 1..])
        .unwrap_or("")
        .trim();
    let status = status_str
        .parse::<u16>()
        .map_err(|_| format!("invalid HTTP status: {status_str}"))?;
    if status == 404 {
        return Ok(HttpFetch::NotFound);
    }
    if !(200..300).contains(&status) {
        return Ok(HttpFetch::HttpError(status));
    }
    let body = stdout[..split].to_vec();
    if body.len() > max_bytes {
        return Err("update metadata exceeded size limit".into());
    }
    Ok(HttpFetch::Ok(body))
}

fn download_file(url: &str, dest: &Path, allowed_origin: Option<&str>) -> Result<(), String> {
    let mut cmd = curl_command(url, allowed_origin)?;
    cmd.args([
        "--fail",
        "--max-time",
        DOWNLOAD_TIMEOUT_SECS,
        "--max-filesize",
        &MAX_PACKAGE_BYTES.to_string(),
        "--output",
    ])
    .arg(dest)
    .arg("--")
    .arg(url)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run {}: {e}", curl_program()))?;
    if !output.status.success() {
        let _ = fs::remove_file(dest);
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            format!("download failed (exit {})", output.status)
        } else {
            detail
        });
    }
    Ok(())
}

// ---- Public check & install primitives ---------------------------------------------------

fn resolve_api_endpoint() -> Result<(String, Option<String>), String> {
    if let Ok(custom) = std::env::var(UPDATE_API_ENV)
        && !custom.trim().is_empty()
    {
        let url = custom.trim().to_owned();
        let origin = url_origin(&url)
            .ok_or_else(|| "invalid RETTY_UPDATE_API_URL".to_owned())?
            .to_owned();
        validate_url(&url, Some(&origin))?;
        return Ok((url, Some(origin)));
    }
    Ok((DEFAULT_LATEST_API.to_owned(), None))
}

pub fn check_latest() -> Result<Option<AvailableUpdate>, String> {
    let (api_url, allowed_origin) = resolve_api_endpoint()?;
    let current = Version::current();
    let platform = Platform::current();
    let mode = InstallMode::detect();
    check_latest_with(
        &api_url,
        allowed_origin.as_deref(),
        &current,
        platform,
        mode,
    )
}

pub fn check_latest_with(
    api_url: &str,
    allowed_origin: Option<&str>,
    current: &Version,
    platform: Option<Platform>,
    install_mode: InstallMode,
) -> Result<Option<AvailableUpdate>, String> {
    match fetch_bytes(
        api_url,
        Some("Accept: application/vnd.github+json"),
        MAX_JSON_BYTES,
        allowed_origin,
    )? {
        HttpFetch::Ok(bytes) => {
            parse_release(&bytes, current, platform, install_mode, allowed_origin)
        }
        // A repository with no published release yet returns 404 for /releases/latest.
        HttpFetch::NotFound => Ok(None),
        HttpFetch::HttpError(403 | 429) => Err("GitHub API rate limit exceeded".into()),
        HttpFetch::HttpError(code) => Err(format!("update server returned HTTP {code}")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Updated in place; caller should quit cleanly if relaunch was scheduled.
    Replaced { version: Version, relaunched: bool },
    /// Verified installer downloaded for manual/package-manager installation.
    Downloaded {
        version: Version,
        path: PathBuf,
        command_hint: Option<String>,
    },
    /// Native Windows MSI installer launched.
    InstallerLaunched { version: Version, path: PathBuf },
}

pub fn install_update(update: &AvailableUpdate, relaunch: bool) -> Result<InstallOutcome, String> {
    let (_, allowed_origin) = resolve_api_endpoint()?;
    install_update_with(update, allowed_origin.as_deref(), relaunch)
}

pub fn install_update_with(
    update: &AvailableUpdate,
    allowed_origin: Option<&str>,
    relaunch: bool,
) -> Result<InstallOutcome, String> {
    let asset = update
        .asset
        .as_ref()
        .ok_or_else(|| "no matching package was found in this release".to_owned())?;

    let checksum_bytes = match fetch_bytes(
        &asset.checksum_url,
        None,
        MAX_CHECKSUM_BYTES,
        allowed_origin,
    )? {
        HttpFetch::Ok(bytes) => bytes,
        HttpFetch::NotFound => {
            return Err(format!("checksum file not found for {}", asset.name));
        }
        HttpFetch::HttpError(code) => {
            return Err(format!("checksum download returned HTTP {code}"));
        }
    };
    let checksum_text = String::from_utf8(checksum_bytes)
        .map_err(|_| "checksum file is not valid UTF-8".to_owned())?;
    let expected_sha256 = parse_sha256_for_asset(&checksum_text, &asset.name)?;

    match &update.install_mode {
        InstallMode::MacAppBundle { app_dir } => {
            let parent = app_dir
                .parent()
                .ok_or_else(|| "application bundle has no parent directory".to_owned())?;
            let stage = make_private_staging_dir(parent, "retty-update")?;
            let result = (|| {
                let archive = stage.join(&asset.name);
                download_and_verify(
                    &asset.download_url,
                    &archive,
                    &expected_sha256,
                    allowed_origin,
                )?;
                let extract = stage.join("extract");
                fs::create_dir(&extract).map_err(|e| format!("create extract dir: {e}"))?;
                safe_extract_tar_gz(&archive, &extract)?;
                let staged_app = find_staged_mac_app(&extract)?;
                verify_staged_mac_app(&staged_app, &update.version)?;
                atomic_replace_dir(app_dir, &staged_app, &stage)?;
                if relaunch {
                    spawn_mac_relaunch(app_dir)?;
                }
                Ok(InstallOutcome::Replaced {
                    version: update.version.clone(),
                    relaunched: relaunch,
                })
            })();
            let _ = fs::remove_dir_all(&stage);
            result
        }
        InstallMode::UnixPortable { dir } => {
            let stage = make_private_staging_dir(dir, "retty-update")?;
            let result = (|| {
                let archive = stage.join(&asset.name);
                download_and_verify(
                    &asset.download_url,
                    &archive,
                    &expected_sha256,
                    allowed_origin,
                )?;
                let extract = stage.join("extract");
                fs::create_dir(&extract).map_err(|e| format!("create extract dir: {e}"))?;
                safe_extract_tar_gz(&archive, &extract)?;
                let root = find_staged_unix_root(&extract)?;
                let staged_bin = root.join("retty");
                verify_staged_binary(&staged_bin, &update.version)?;
                atomic_replace_unix_portable(dir, &root, &stage)?;
                if relaunch {
                    spawn_unix_relaunch(&dir.join("retty"))?;
                }
                Ok(InstallOutcome::Replaced {
                    version: update.version.clone(),
                    relaunched: relaunch,
                })
            })();
            let _ = fs::remove_dir_all(&stage);
            result
        }
        InstallMode::DebianPackage => {
            let dest = save_verified_download(asset, &expected_sha256, allowed_origin)?;
            let hint = format!("sudo apt install ./{}", asset.name);
            Ok(InstallOutcome::Downloaded {
                version: update.version.clone(),
                path: dest,
                command_hint: Some(hint),
            })
        }
        InstallMode::MacAppReadOnly | InstallMode::ReadOnlyManual => {
            let dest = save_verified_download(asset, &expected_sha256, allowed_origin)?;
            Ok(InstallOutcome::Downloaded {
                version: update.version.clone(),
                path: dest,
                command_hint: None,
            })
        }
        InstallMode::WindowsMsi => {
            let dest = save_verified_download(asset, &expected_sha256, allowed_origin)?;
            if relaunch {
                spawn_windows_msi(&dest)?;
                Ok(InstallOutcome::InstallerLaunched {
                    version: update.version.clone(),
                    path: dest,
                })
            } else {
                Ok(InstallOutcome::Downloaded {
                    version: update.version.clone(),
                    path: dest,
                    command_hint: None,
                })
            }
        }
        InstallMode::WindowsPortable { dir } => {
            let stage = make_private_staging_dir(dir, "retty-update")?;
            let archive = stage.join(&asset.name);
            if let Err(err) = download_and_verify(
                &asset.download_url,
                &archive,
                &expected_sha256,
                allowed_origin,
            ) {
                let _ = fs::remove_dir_all(&stage);
                return Err(err);
            }
            let extract = stage.join("extract");
            if let Err(err) = fs::create_dir(&extract)
                .map_err(|e| format!("create extract dir: {e}"))
                .and_then(|_| safe_extract_zip_windows(&archive, &extract))
            {
                let _ = fs::remove_dir_all(&stage);
                return Err(err);
            }
            let staged_exe = extract.join("Retty").join("retty.exe");
            if let Err(err) = verify_staged_binary(&staged_exe, &update.version) {
                let _ = fs::remove_dir_all(&stage);
                return Err(err);
            }
            if relaunch {
                spawn_windows_portable_swap(dir, &extract.join("Retty"), &stage)?;
                Ok(InstallOutcome::Replaced {
                    version: update.version.clone(),
                    relaunched: true,
                })
            } else {
                let _ = fs::remove_dir_all(&stage);
                Ok(InstallOutcome::Replaced {
                    version: update.version.clone(),
                    relaunched: false,
                })
            }
        }
    }
}

fn download_and_verify(
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    allowed_origin: Option<&str>,
) -> Result<(), String> {
    download_file(url, dest, allowed_origin)?;
    let actual = file_sha256(dest).map_err(|e| format!("checksum read failed: {e}"))?;
    if actual != expected_sha256 {
        let _ = fs::remove_file(dest);
        return Err(format!(
            "SHA-256 verification failed (expected {expected_sha256}, got {actual})"
        ));
    }
    Ok(())
}

fn save_verified_download(
    asset: &ReleaseAsset,
    expected_sha256: &str,
    allowed_origin: Option<&str>,
) -> Result<PathBuf, String> {
    let dir = download_destination_dir()?;
    fs::create_dir_all(&dir).map_err(|e| format!("create download dir: {e}"))?;
    let temp = dir.join(format!(".{}.part-{}", asset.name, std::process::id()));
    download_and_verify(&asset.download_url, &temp, expected_sha256, allowed_origin)?;
    let final_path = dir.join(&asset.name);
    fs::rename(&temp, &final_path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        format!("finalize download: {e}")
    })?;
    Ok(final_path)
}

fn download_destination_dir() -> Result<PathBuf, String> {
    let downloads = crate::config::home_dir().join("Downloads");
    if downloads.is_dir() && dir_is_writable(&downloads) {
        return Ok(downloads);
    }
    Ok(crate::config::config_dir().join("updates"))
}

fn make_private_staging_dir(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = parent.join(format!(".{prefix}-{}-{stamp:x}", std::process::id()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| format!("create staging dir: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(&path).map_err(|e| format!("create staging dir: {e}"))?;
    }
    Ok(path)
}

fn validate_archive_entry(entry: &str) -> Result<(), String> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(format!("archive contains absolute path: {trimmed}"));
    }
    for component in path.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(format!("archive contains unsafe path: {trimmed}"));
        }
    }
    Ok(())
}

fn safe_extract_tar_gz(archive: &Path, dest: &Path) -> Result<(), String> {
    let listing = Command::new("tar")
        .arg("-tzf")
        .arg(archive)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to run tar: {e}"))?;
    if !listing.status.success() {
        return Err(format!(
            "invalid archive: {}",
            String::from_utf8_lossy(&listing.stderr).trim()
        ));
    }
    for line in String::from_utf8_lossy(&listing.stdout).lines() {
        validate_archive_entry(line)?;
    }
    let extract = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to extract archive: {e}"))?;
    if !extract.status.success() {
        return Err(format!(
            "extract failed: {}",
            String::from_utf8_lossy(&extract.stderr).trim()
        ));
    }
    Ok(())
}

fn safe_extract_zip_windows(archive: &Path, dest: &Path) -> Result<(), String> {
    let mut list = Command::new("tar.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        list.creation_flags(0x0800_0000);
    }
    let listing = list
        .arg("-tf")
        .arg(archive)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to inspect zip: {e}"))?;
    if !listing.status.success() {
        return Err("invalid zip archive".into());
    }
    for line in String::from_utf8_lossy(&listing.stdout).lines() {
        validate_archive_entry(line)?;
    }
    let mut extract = Command::new("tar.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        extract.creation_flags(0x0800_0000);
    }
    let out = extract
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to extract zip: {e}"))?;
    if !out.status.success() {
        return Err("zip extraction failed".into());
    }
    Ok(())
}

fn find_staged_unix_root(extract: &Path) -> Result<PathBuf, String> {
    if let Some(plat) = Platform::current() {
        let preferred = extract.join(plat.archive_root_name());
        if preferred.join("retty").is_file() {
            return Ok(preferred);
        }
    }
    for entry in fs::read_dir(extract).map_err(|e| format!("read extract dir: {e}"))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() && path.join("retty").is_file() {
            return Ok(path);
        }
    }
    Err("extracted archive does not contain retty binary".into())
}

fn find_staged_mac_app(extract: &Path) -> Result<PathBuf, String> {
    let root = find_staged_unix_root(extract)?;
    let app = root.join("Retty.app");
    if app.join("Contents/MacOS/retty").is_file() {
        return Ok(app);
    }
    Err("extracted archive does not contain Retty.app".into())
}

fn verify_regular_non_symlink(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("missing expected file {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("refusing non-regular file {}", path.display()));
    }
    Ok(())
}

fn verify_staged_binary(binary: &Path, expected: &Version) -> Result<(), String> {
    verify_regular_non_symlink(binary)?;
    let mut cmd = Command::new(binary);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("staged binary check failed: {e}"))?;
    if !output.status.success() {
        return Err("staged binary failed --version self-check".into());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first_line = stdout.lines().next().unwrap_or("").trim();
    let expected_prefix = format!("retty {expected}");
    if first_line != expected_prefix {
        return Err(format!(
            "staged version mismatch: expected '{expected_prefix}', got '{first_line}'"
        ));
    }
    Ok(())
}

fn verify_staged_mac_app(app_dir: &Path, expected: &Version) -> Result<(), String> {
    verify_staged_binary(&app_dir.join("Contents/MacOS/retty"), expected)?;
    if cfg!(target_os = "macos") {
        let out = Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(app_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("codesign verify failed: {e}"))?;
        if !out.status.success() {
            return Err("staged Retty.app failed signature verification".into());
        }
    }
    Ok(())
}

fn atomic_replace_dir(target: &Path, staged: &Path, stage: &Path) -> Result<(), String> {
    let backup = stage.join("previous.app");
    fs::rename(target, &backup).map_err(|e| format!("backup existing app failed: {e}"))?;
    if let Err(err) = fs::rename(staged, target) {
        let _ = fs::rename(&backup, target);
        return Err(format!("install new app failed: {err}"));
    }
    Ok(())
}

fn replace_file_atomic(src: &Path, dest: &Path) -> Result<(), String> {
    verify_regular_non_symlink(src)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_file_name(format!(
        ".{}.new-{}",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("retty"),
        std::process::id()
    ));
    fs::copy(src, &tmp).map_err(|e| format!("stage {}: {e}", dest.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
    }
    if let Err(err) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("replace {}: {err}", dest.display()));
    }
    Ok(())
}

fn atomic_replace_unix_portable(
    target_dir: &Path,
    staged_root: &Path,
    stage: &Path,
) -> Result<(), String> {
    let target_bin = target_dir.join("retty");
    let backup_bin = stage.join("retty.backup");
    if target_bin.is_file() {
        fs::copy(&target_bin, &backup_bin).map_err(|e| format!("backup current binary: {e}"))?;
    }

    let apply = || -> Result<(), String> {
        replace_file_atomic(&staged_root.join("retty"), &target_bin)?;
        let staged_daemon = staged_root.join("retty-daemon");
        if staged_daemon.is_file() {
            replace_file_atomic(&staged_daemon, &target_dir.join("retty-daemon"))?;
        }
        let staged_daemons = staged_root.join("daemons");
        if staged_daemons.is_dir() {
            for entry in fs::read_dir(&staged_daemons).map_err(|e| e.to_string())? {
                let path = entry.map_err(|e| e.to_string())?.path();
                if path.is_file()
                    && let Some(name) = path.file_name()
                {
                    replace_file_atomic(&path, &target_dir.join("daemons").join(name))?;
                }
            }
        }
        Ok(())
    };

    if let Err(err) = apply() {
        if backup_bin.is_file() {
            let _ = replace_file_atomic(&backup_bin, &target_bin);
        }
        return Err(err);
    }
    Ok(())
}

fn spawn_mac_relaunch(app_dir: &Path) -> Result<(), String> {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 0.5; open -n \"$1\"", "_"])
        .arg(app_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
        .map_err(|e| format!("failed to relaunch app: {e}"))?;
    Ok(())
}

fn spawn_unix_relaunch(binary: &Path) -> Result<(), String> {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 0.5; exec \"$1\"", "_"])
        .arg(binary)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
        .map_err(|e| format!("failed to relaunch binary: {e}"))?;
    Ok(())
}

fn spawn_windows_msi(msi: &Path) -> Result<(), String> {
    let mut cmd = Command::new("msiexec.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.arg("/i")
        .arg(msi)
        .arg("/passive")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch MSI installer: {e}"))?;
    Ok(())
}

fn spawn_windows_portable_swap(
    target_dir: &Path,
    staged_root: &Path,
    stage: &Path,
) -> Result<(), String> {
    let pid = std::process::id();
    let script = stage.join("swap.ps1");
    let body = "param($PidToWait,$Src,$Dst,$Stage)\n\
                try { Wait-Process -Id $PidToWait -Timeout 30 -ErrorAction SilentlyContinue } catch {}\n\
                Start-Sleep -Milliseconds 300\n\
                Copy-Item -Path (Join-Path $Src '*') -Destination $Dst -Recurse -Force\n\
                Start-Process -FilePath (Join-Path $Dst 'retty.exe')\n\
                Start-Sleep -Milliseconds 500\n\
                Remove-Item -LiteralPath $Stage -Recurse -Force -ErrorAction SilentlyContinue\n";
    fs::write(&script, body).map_err(|e| format!("write swap script: {e}"))?;
    let mut cmd = Command::new("powershell.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
    ])
    .arg(&script)
    .arg(pid.to_string())
    .arg(staged_root)
    .arg(target_dir)
    .arg(stage)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .map_err(|e| format!("failed to start Windows swap helper: {e}"))?;
    Ok(())
}

// ---- Non-blocking UI manager -------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate,
    Available(AvailableUpdate),
    Installing(AvailableUpdate),
    Restarting(Version),
    Downloaded {
        version: Version,
        path: PathBuf,
        command_hint: Option<String>,
    },
    Error {
        message: String,
        manual: bool,
    },
}

enum WorkerEvent {
    Checked {
        manual: bool,
        result: Result<Option<AvailableUpdate>, String>,
    },
    Installed(Result<InstallOutcome, String>),
}

#[derive(Debug)]
pub enum PollEffect {
    None,
    Notice(String),
    Warn(String),
    QuitForRestart,
}

pub struct Manager {
    pub status: Status,
    started_at: Instant,
    last_check: Option<Instant>,
    auto_enabled: bool,
    worker: Option<mpsc::Receiver<WorkerEvent>>,
}

impl Default for Manager {
    fn default() -> Self {
        Self::new(false)
    }
}

impl Manager {
    /// `auto_enabled` is false for tests and `--snap`/`--scene` previews so they
    /// never make outbound network requests.
    pub fn new(auto_enabled: bool) -> Self {
        Self {
            status: Status::Idle,
            started_at: Instant::now(),
            last_check: None,
            auto_enabled,
            worker: None,
        }
    }

    pub fn available(&self) -> Option<&AvailableUpdate> {
        match &self.status {
            Status::Available(update) | Status::Installing(update) => Some(update),
            _ => None,
        }
    }

    pub fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::Checking { .. } | Status::Installing(_) | Status::Restarting(_)
        )
    }

    pub fn check_now(&mut self, manual: bool, wake_slot: SharedWaker) {
        if self.busy() {
            return;
        }
        self.status = Status::Checking { manual };
        self.last_check = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        std::thread::Builder::new()
            .name("retty-update-check".into())
            .spawn(move || {
                let result = check_latest();
                let _ = tx.send(WorkerEvent::Checked { manual, result });
                wake(&wake_slot);
            })
            .ok();
    }

    pub fn start_install(&mut self, wake_slot: SharedWaker) {
        let Status::Available(update) = &self.status else {
            return;
        };
        let update = update.clone();
        self.status = Status::Installing(update.clone());
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        std::thread::Builder::new()
            .name("retty-update-install".into())
            .spawn(move || {
                let result = install_update(&update, true);
                let _ = tx.send(WorkerEvent::Installed(result));
                wake(&wake_slot);
            })
            .ok();
    }

    pub fn poll(&mut self, auto_check_updates: bool, wake_slot: SharedWaker) -> (bool, PollEffect) {
        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Ok(event) => {
                    self.worker = None;
                    return (true, self.apply_event(event));
                }
                Err(mpsc::TryRecvError::Empty) => return (false, PollEffect::None),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.worker = None;
                    if self.busy() {
                        self.status = Status::Error {
                            message: "update task interrupted".into(),
                            manual: true,
                        };
                        return (true, PollEffect::None);
                    }
                }
            }
        }

        if self.auto_enabled && auto_check_updates && !self.busy() {
            let now = Instant::now();
            let due = match self.last_check {
                None => now.duration_since(self.started_at) >= STARTUP_CHECK_DELAY,
                Some(prev) => now.duration_since(prev) >= AUTO_CHECK_INTERVAL,
            };
            if due {
                self.check_now(false, wake_slot);
                return (true, PollEffect::None);
            }
        }
        (false, PollEffect::None)
    }

    fn apply_event(&mut self, event: WorkerEvent) -> PollEffect {
        match event {
            WorkerEvent::Checked { manual, result } => match result {
                Ok(Some(update)) => {
                    let version = update.version.to_string();
                    self.status = Status::Available(update);
                    if manual {
                        PollEffect::Notice(tr!("update.found", version = version))
                    } else {
                        PollEffect::None
                    }
                }
                Ok(None) => {
                    self.status = Status::UpToDate;
                    if manual {
                        PollEffect::Notice(tr!("update.upToDate").into())
                    } else {
                        PollEffect::None
                    }
                }
                Err(error) => {
                    self.status = Status::Error {
                        message: error.clone(),
                        manual,
                    };
                    if manual {
                        PollEffect::Warn(tr!("update.failed", error = error))
                    } else {
                        PollEffect::None
                    }
                }
            },
            WorkerEvent::Installed(result) => match result {
                Ok(InstallOutcome::Replaced {
                    version,
                    relaunched,
                }) => {
                    self.status = Status::Restarting(version.clone());
                    if relaunched {
                        PollEffect::QuitForRestart
                    } else {
                        PollEffect::Notice(tr!("update.restarting", version = version))
                    }
                }
                Ok(InstallOutcome::InstallerLaunched { version, path }) => {
                    self.status = Status::Downloaded {
                        version: version.clone(),
                        path,
                        command_hint: None,
                    };
                    PollEffect::Notice(tr!("update.installerLaunched", version = version))
                }
                Ok(InstallOutcome::Downloaded {
                    version,
                    path,
                    command_hint,
                }) => {
                    let file = path.display().to_string();
                    self.status = Status::Downloaded {
                        version,
                        path,
                        command_hint,
                    };
                    PollEffect::Notice(tr!("update.downloaded", path = file))
                }
                Err(error) => {
                    self.status = Status::Error {
                        message: error.clone(),
                        manual: true,
                    };
                    PollEffect::Warn(tr!("update.failed", error = error))
                }
            },
        }
    }
}

// ---- CLI entry points --------------------------------------------------------------------

pub fn run_check_cli() -> Result<(), String> {
    let current = Version::current();
    match check_latest()? {
        Some(update) => {
            println!("Retty {current} -> {} available", update.tag);
            println!("Release: {}", update.html_url);
            if let Some(asset) = &update.asset {
                println!("Package: {}", asset.name);
            }
        }
        None => {
            println!("Retty {current} is up to date.");
        }
    }
    Ok(())
}

pub fn run_update_cli() -> Result<(), String> {
    let current = Version::current();
    let Some(update) = check_latest()? else {
        println!("Retty {current} is already up to date.");
        return Ok(());
    };
    println!("Updating Retty {current} -> {}...", update.tag);
    match install_update(&update, false)? {
        InstallOutcome::Replaced { version, .. } => {
            println!("Updated Retty to {version}. Restart Retty to use the new version.");
        }
        InstallOutcome::Downloaded {
            version,
            path,
            command_hint,
        } => {
            println!(
                "Downloaded and verified Retty {version}: {}",
                path.display()
            );
            if let Some(cmd) = command_hint {
                println!("Install with: {cmd}");
            }
        }
        InstallOutcome::InstallerLaunched { version, path } => {
            println!("Launched Retty {version} installer: {}", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::io::Write as _;
    #[cfg(unix)]
    use std::net::TcpListener;

    #[test]
    fn semver_ordering_handles_v_prefix_and_prerelease() {
        let v010 = Version::parse("v0.1.0").unwrap();
        let v020_rc1 = Version::parse("0.2.0-rc.1").unwrap();
        let v020_rc2 = Version::parse("0.2.0-rc.2").unwrap();
        let v020_rc10 = Version::parse("0.2.0-rc.10").unwrap();
        let v020 = Version::parse("v0.2.0").unwrap();
        let v100 = Version::parse("1.0.0+meta").unwrap();
        assert!(v010 < v020_rc1);
        assert!(v020_rc1 < v020_rc2);
        assert!(v020_rc2 < v020_rc10);
        assert!(v020_rc10 < v020);
        assert!(v020 < v100);
        assert!(Version::parse("not-a-version").is_none());
        assert!(Version::parse("0.1").is_none());
    }

    #[test]
    fn detects_install_modes_across_platforms() {
        let yes = |_: &Path| true;
        let no = |_: &Path| false;

        assert_eq!(
            detect_install_mode(
                "macos",
                Path::new("/Applications/Retty.app/Contents/MacOS/retty"),
                false,
                None,
                yes,
            ),
            InstallMode::MacAppBundle {
                app_dir: PathBuf::from("/Applications/Retty.app")
            }
        );
        assert_eq!(
            detect_install_mode(
                "macos",
                Path::new("/Applications/Retty.app/Contents/MacOS/retty"),
                false,
                None,
                no,
            ),
            InstallMode::MacAppReadOnly
        );
        assert_eq!(
            detect_install_mode("linux", Path::new("/usr/lib/retty/retty"), false, None, yes),
            InstallMode::DebianPackage
        );
        assert_eq!(
            detect_install_mode("linux", Path::new("/home/u/retty/retty"), true, None, yes),
            InstallMode::DebianPackage
        );
        assert_eq!(
            detect_install_mode("linux", Path::new("/home/u/retty/retty"), false, None, yes),
            InstallMode::UnixPortable {
                dir: PathBuf::from("/home/u/retty")
            }
        );
        assert_eq!(
            detect_install_mode(
                "windows",
                Path::new("C:/Users/u/AppData/Local/Programs/Retty/retty.exe"),
                false,
                Some(Path::new("C:/Users/u/AppData/Local")),
                yes,
            ),
            InstallMode::WindowsMsi
        );
        assert_eq!(
            detect_install_mode(
                "windows",
                Path::new("C:/Tools/Retty/retty.exe"),
                false,
                Some(Path::new("C:/Users/u/AppData/Local")),
                yes,
            ),
            InstallMode::WindowsPortable {
                dir: PathBuf::from("C:/Tools/Retty")
            }
        );
    }

    #[test]
    fn parses_release_selects_assets_and_enforces_url_allowlist() {
        let json = br#"{
          "tag_name": "v0.2.0",
          "html_url": "https://github.com/cyber-fishing/retty/releases/tag/v0.2.0",
          "body": "Fixes and auto-update",
          "draft": false,
          "prerelease": false,
          "assets": [
            {
              "name": "retty-linux-x86_64.tar.gz",
              "browser_download_url": "https://github.com/cyber-fishing/retty/releases/download/v0.2.0/retty-linux-x86_64.tar.gz",
              "size": 1024
            },
            {
              "name": "retty-linux-x86_64.tar.gz.sha256",
              "browser_download_url": "https://github.com/cyber-fishing/retty/releases/download/v0.2.0/retty-linux-x86_64.tar.gz.sha256",
              "size": 90
            },
            {
              "name": "retty_0.2.0_amd64.deb",
              "browser_download_url": "https://github.com/cyber-fishing/retty/releases/download/v0.2.0/retty_0.2.0_amd64.deb",
              "size": 2048
            },
            {
              "name": "SHA256SUMS.txt",
              "browser_download_url": "https://github.com/cyber-fishing/retty/releases/download/v0.2.0/SHA256SUMS.txt",
              "size": 300
            }
          ]
        }"#;
        let v010 = Version::parse("0.1.0").unwrap();
        let portable = parse_release(
            json,
            &v010,
            Some(Platform::LinuxX86_64),
            InstallMode::UnixPortable {
                dir: PathBuf::from("/tmp/retty"),
            },
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(portable.version, Version::parse("0.2.0").unwrap());
        assert_eq!(
            portable.asset.as_ref().unwrap().name,
            "retty-linux-x86_64.tar.gz"
        );
        assert!(
            portable
                .asset
                .as_ref()
                .unwrap()
                .checksum_url
                .ends_with(".sha256")
        );

        let deb = parse_release(
            json,
            &v010,
            Some(Platform::LinuxX86_64),
            InstallMode::DebianPackage,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(deb.asset.as_ref().unwrap().name, "retty_0.2.0_amd64.deb");
        assert!(
            deb.asset
                .as_ref()
                .unwrap()
                .checksum_url
                .ends_with("SHA256SUMS.txt")
        );

        // Same version returns None.
        let v020 = Version::parse("0.2.0").unwrap();
        assert!(
            parse_release(
                json,
                &v020,
                Some(Platform::LinuxX86_64),
                InstallMode::DebianPackage,
                None
            )
            .unwrap()
            .is_none()
        );

        // Rejects non-HTTPS and untrusted hosts.
        assert!(validate_url("http://github.com/cyber-fishing/retty", None).is_err());
        assert!(validate_url("https://evil.example/retty.tar.gz", None).is_err());
        assert!(
            validate_url(
                "https://objects.githubusercontent.com/release/retty.tar.gz",
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn parses_single_and_multi_entry_sha256_files() {
        let a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let b = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let multi = format!("{a}  retty-linux-x86_64.tar.gz\n{b} *retty_0.2.0_amd64.deb\n");
        assert_eq!(
            parse_sha256_for_asset(&multi, "retty-linux-x86_64.tar.gz").unwrap(),
            a
        );
        assert_eq!(
            parse_sha256_for_asset(&multi, "retty_0.2.0_amd64.deb").unwrap(),
            b
        );
        assert!(parse_sha256_for_asset(&multi, "other.tar.gz").is_err());
        assert_eq!(parse_sha256_for_asset(a, "anything").unwrap(), a);
    }

    #[test]
    fn rejects_path_traversal_archive_entries() {
        assert!(validate_archive_entry("retty-linux-x86_64/retty").is_ok());
        assert!(validate_archive_entry("/etc/passwd").is_err());
        assert!(validate_archive_entry("../escape").is_err());
        assert!(validate_archive_entry("retty/../../escape").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn end_to_end_mock_http_check_verify_and_atomic_portable_swap() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let install_dir = tmp.path().join("installed");
        fs::create_dir_all(install_dir.join("daemons")).unwrap();

        // Write an existing "v0.1.0" portable install.
        let old_bin = install_dir.join("retty");
        fs::write(&old_bin, "#!/bin/sh\necho 'retty 0.1.0'\n").unwrap();
        fs::set_permissions(&old_bin, fs::Permissions::from_mode(0o755)).unwrap();

        // Build a valid tar.gz archive containing "v0.2.0" retty + retty-daemon.
        let plat = Platform::current().unwrap();
        let asset_name = plat.portable_asset_name(&Version::parse("0.2.0").unwrap());
        let pkg_stage = tmp.path().join("pkg");
        let pkg_root = pkg_stage.join(plat.archive_root_name());
        fs::create_dir_all(pkg_root.join("daemons")).unwrap();
        let new_bin = pkg_root.join("retty");
        fs::write(&new_bin, "#!/bin/sh\necho 'retty 0.2.0'\n").unwrap();
        fs::set_permissions(&new_bin, fs::Permissions::from_mode(0o755)).unwrap();
        let new_daemon = pkg_root.join("retty-daemon");
        fs::write(&new_daemon, "#!/bin/sh\necho '0.2.0-test'\n").unwrap();
        fs::set_permissions(&new_daemon, fs::Permissions::from_mode(0o755)).unwrap();

        let archive_path = tmp.path().join(&asset_name);
        let tar_ok = Command::new("tar")
            .arg("-czf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&pkg_stage)
            .arg(plat.archive_root_name())
            .status()
            .unwrap();
        assert!(tar_ok.success());
        let archive_bytes = fs::read(&archive_path).unwrap();
        let digest = file_sha256(&archive_path).unwrap();
        let checksum_body = format!("{digest}  {asset_name}\n").into_bytes();

        // Start a minimal loopback HTTP server serving /latest, /pkg, /sha256, and /bad-sha256.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let release_json = format!(
            r#"{{
              "tag_name": "v0.2.0",
              "html_url": "{origin}/releases/v0.2.0",
              "body": "Test release",
              "draft": false,
              "prerelease": false,
              "assets": [
                {{"name": "{asset_name}", "browser_download_url": "{origin}/pkg", "size": {}}},
                {{"name": "{asset_name}.sha256", "browser_download_url": "{origin}/sha256", "size": {}}}
              ]
            }}"#,
            archive_bytes.len(),
            checksum_body.len()
        )
        .into_bytes();

        let bad_checksum = format!("{}  {asset_name}\n", "0".repeat(64)).into_bytes();
        let server_json = release_json.clone();
        let server_pkg = archive_bytes.clone();
        let server_sha = checksum_body.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..5 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let first = String::from_utf8_lossy(&req[..n]);
                let path = first
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body): (&str, &[u8]) = match path {
                    "/latest" => ("200 OK", &server_json),
                    "/pkg" => ("200 OK", &server_pkg),
                    "/sha256" => ("200 OK", &server_sha),
                    "/bad-sha256" => ("200 OK", &bad_checksum),
                    _ => ("404 Not Found", b""),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let api_url = format!("{origin}/latest");
        let mode = InstallMode::UnixPortable {
            dir: install_dir.clone(),
        };
        let found = check_latest_with(
            &api_url,
            Some(&origin),
            &Version::parse("0.1.0").unwrap(),
            Some(plat),
            mode,
        )
        .unwrap()
        .expect("should find v0.2.0");

        // 1. Tampered SHA-256 must fail and leave existing 0.1.0 binary untouched.
        let mut bad = found.clone();
        bad.asset.as_mut().unwrap().checksum_url = format!("{origin}/bad-sha256");
        let err = install_update_with(&bad, Some(&origin), false).unwrap_err();
        assert!(err.contains("SHA-256"), "unexpected error: {err}");
        let still_old = Command::new(&old_bin).arg("--version").output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&still_old.stdout).trim(),
            "retty 0.1.0"
        );

        // 2. Valid SHA-256 atomically swaps binary + daemon without relaunching.
        let outcome = install_update_with(&found, Some(&origin), false).unwrap();
        assert_eq!(
            outcome,
            InstallOutcome::Replaced {
                version: Version::parse("0.2.0").unwrap(),
                relaunched: false,
            }
        );
        let now_new = Command::new(&old_bin).arg("--version").output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&now_new.stdout).trim(),
            "retty 0.2.0"
        );
        assert!(install_dir.join("retty-daemon").is_file());

        let _ = server.join();
    }
}
