//! Explicit opt-in installer, uninstaller, and health probe for `retty-net-helper`.
//!
//! Never invoked automatically by `retty` or `retty-daemon`: the user explicitly runs
//! `sudo retty-net-helper install` or `sudo retty-net-helper uninstall`.

#![cfg(target_os = "linux")]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::bpf_maps::{find_bpftool, verify_bpftool};
use crate::protocol::{
    DEFAULT_BPF_OBJ_PATH, DEFAULT_CGROUP_ROOT, DEFAULT_HELPER_SOCKET, HelperRequest,
    HelperResponse, build_id,
};
use crate::server::rpc_call;

const BPF_SOURCE: &str = include_str!("../bpf/retty_cgroup_redirect.c");
const SYSTEMD_UNIT_PATH: &str = "/etc/systemd/system/retty-net-helper.service";
const INSTALLED_BIN_PATH: &str = "/usr/local/bin/retty-net-helper";
const SERVICE_NAME: &str = "retty-net-helper.service";

const HEALTH_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(150);

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HelperStatus {
    pub version: String,
    pub build: String,
    pub running_version: Option<String>,
    pub running_build: Option<String>,
    pub ebpf_ready: bool,
    pub ipv6_ready: bool,
    pub cgroup_v2: bool,
    pub bpf_fs: bool,
    pub socket_path: String,
    pub helper_running: bool,
    pub reason: Option<String>,
}

pub fn probe_status(socket_path: &Path) -> HelperStatus {
    let cgroup_v2 = Path::new("/sys/fs/cgroup/cgroup.controllers").exists();
    let bpf_fs = Path::new("/sys/fs/bpf").is_dir();
    probe_status_with(socket_path, cgroup_v2, bpf_fs, |sock| {
        rpc_call(sock, &HelperRequest::Ping)
    })
}

fn probe_status_with(
    socket_path: &Path,
    cgroup_v2: bool,
    bpf_fs: bool,
    ping: impl FnOnce(&Path) -> io::Result<HelperResponse>,
) -> HelperStatus {
    let version = env!("CARGO_PKG_VERSION").to_owned();
    let build = build_id().to_owned();
    let socket_str = socket_path.display().to_string();

    if !cgroup_v2 {
        return HelperStatus {
            version,
            build,
            running_version: None,
            running_build: None,
            ebpf_ready: false,
            ipv6_ready: false,
            cgroup_v2: false,
            bpf_fs,
            socket_path: socket_str,
            helper_running: false,
            reason: Some("cgroup v2 unified hierarchy not mounted at /sys/fs/cgroup".into()),
        };
    }
    if !bpf_fs {
        return HelperStatus {
            version,
            build,
            running_version: None,
            running_build: None,
            ebpf_ready: false,
            ipv6_ready: false,
            cgroup_v2,
            bpf_fs: false,
            socket_path: socket_str,
            helper_running: false,
            reason: Some("bpffs not mounted at /sys/fs/bpf".into()),
        };
    }

    match ping(socket_path) {
        Ok(HelperResponse::Pong {
            version: running_version,
            build: running_build,
            ebpf_ready,
            ipv6_ready,
            ..
        }) => {
            let running_build_opt = (!running_build.is_empty()).then_some(running_build);
            let reason = if !ebpf_ready {
                Some("helper running but BPF backend not ready".into())
            } else {
                None
            };
            HelperStatus {
                version,
                build,
                running_version: Some(running_version),
                running_build: running_build_opt,
                ebpf_ready,
                ipv6_ready,
                cgroup_v2,
                bpf_fs,
                socket_path: socket_str,
                helper_running: true,
                reason,
            }
        }
        Ok(HelperResponse::Error { message }) => HelperStatus {
            version,
            build,
            running_version: None,
            running_build: None,
            ebpf_ready: false,
            ipv6_ready: false,
            cgroup_v2,
            bpf_fs,
            socket_path: socket_str,
            helper_running: true,
            reason: Some(message),
        },
        Ok(_) => HelperStatus {
            version,
            build,
            running_version: None,
            running_build: None,
            ebpf_ready: false,
            ipv6_ready: false,
            cgroup_v2,
            bpf_fs,
            socket_path: socket_str,
            helper_running: true,
            reason: Some("unexpected response from helper".into()),
        },
        Err(err) => HelperStatus {
            version,
            build,
            running_version: None,
            running_build: None,
            ebpf_ready: false,
            ipv6_ready: false,
            cgroup_v2,
            bpf_fs,
            socket_path: socket_str,
            helper_running: false,
            reason: Some(format!("helper not installed or not running ({err})")),
        },
    }
}

fn require_root() -> io::Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "run with sudo (root privileges required only for explicit install/uninstall)",
        ));
    }
    Ok(())
}

fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent()
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
}

/// Atomically installs `src` to `dst` with explicit `0o755` permissions (independent of source
/// mode or process umask) and no setuid/setgid or group/other write bits.
pub(crate) fn install_binary_atomic(
    src: &Path,
    dst: &Path,
    set_root_owner: bool,
) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }

    let same_path = match (fs::canonicalize(src), fs::canonicalize(dst)) {
        (Ok(a), Ok(b)) => a == b,
        _ => src == dst,
    };
    if same_path {
        fs::set_permissions(dst, fs::Permissions::from_mode(0o755))?;
        if set_root_owner {
            chown(dst, Some(0), Some(0))?;
        }
        return Ok(());
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dst.with_file_name(format!(
        ".retty-net-helper.{}.{seq}.tmp",
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);

    let result = (|| -> io::Result<()> {
        let mut reader = File::open(src)?;
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&tmp)?;
        io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        drop(writer);
        // Explicitly apply 0755 after creation so restrictive process umask (e.g. 077)
        // or source mode 0700 cannot strip group/other read+exec bits.
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        if set_root_owner {
            chown(&tmp, Some(0), Some(0))?;
        }
        fs::rename(&tmp, dst)?;
        sync_parent_dir(dst);
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_file_atomic(dst: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("retty-file");
    let tmp = dst.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);

    let result = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, dst)?;
        sync_parent_dir(dst);
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn compile_embedded_bpf(out_obj: &Path) -> io::Result<()> {
    let clang = find_clang()?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!(
        "retty-net-helper-build-{}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&tmp_dir)?;
    let src_path = tmp_dir.join("retty_cgroup_redirect.c");
    let tmp_obj = tmp_dir.join("retty_cgroup_redirect.o");
    fs::write(&src_path, BPF_SOURCE)?;

    let mut cmd = Command::new(&clang);
    cmd.args(["-O2", "-g", "-target", "bpf", "-Wall", "-Werror"]);
    for arch_inc in [
        "/usr/include/x86_64-linux-gnu",
        "/usr/include/aarch64-linux-gnu",
    ] {
        if Path::new(arch_inc).is_dir() {
            cmd.arg(format!("-I{arch_inc}"));
        }
    }
    cmd.arg("-c").arg(&src_path).arg("-o").arg(&tmp_obj);
    let out = cmd.output();
    let result = match out {
        Ok(o) if o.status.success() => {
            let compiled = fs::read(&tmp_obj)?;
            write_file_atomic(out_obj, &compiled, 0o644)
        }
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            Err(io::Error::other(format!(
                "clang failed to compile eBPF program: {}",
                stderr.trim()
            )))
        }
        Err(err) => Err(err),
    };
    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

fn find_clang() -> io::Result<PathBuf> {
    for p in ["/usr/bin/clang", "/usr/local/bin/clang"] {
        if Path::new(p).is_file() {
            return Ok(PathBuf::from(p));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "clang not found (install clang to compile the cgroup eBPF object)",
    ))
}

fn find_systemctl() -> io::Result<PathBuf> {
    for p in ["/usr/bin/systemctl", "/bin/systemctl"] {
        if Path::new(p).is_file() {
            return Ok(PathBuf::from(p));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "systemctl not found (systemd is required for retty-net-helper service management)",
    ))
}

/// Checks Linux prerequisites and reports actionable diagnostics without ever invoking
/// a distribution package manager.
fn preflight_prerequisites() -> io::Result<()> {
    let mut missing: Vec<String> = Vec::new();
    if !Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
        missing.push("cgroup v2 unified hierarchy (/sys/fs/cgroup/cgroup.controllers)".into());
    }
    if !Path::new("/sys/fs/bpf").is_dir() {
        missing.push("bpffs (/sys/fs/bpf)".into());
    }
    if find_clang().is_err() {
        missing.push("clang (/usr/bin/clang)".into());
    }
    match find_bpftool() {
        Ok(bpftool) => {
            if let Err(err) = verify_bpftool(&bpftool) {
                missing.push(format!(
                    "working bpftool ({err}; on Ubuntu also install linux-tools-$(uname -r))"
                ));
            }
        }
        Err(_) => {
            missing.push(
                "bpftool (/usr/sbin/bpftool, /usr/bin/bpftool, or /usr/local/bin/bpftool)".into(),
            );
        }
    }
    if !Path::new("/usr/include/linux/bpf.h").is_file() {
        missing.push("Linux kernel UAPI headers (/usr/include/linux/bpf.h)".into());
    }
    if find_systemctl().is_err() {
        missing.push("systemd / systemctl".into());
    }
    if !missing.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "missing prerequisites for eBPF helper: {}; install required system tools and retry",
                missing.join(", ")
            ),
        ));
    }
    Ok(())
}

/// Abstract service lifecycle controller so unit tests verify enable/restart/failure paths
/// without root or real systemd.
trait ServiceControl {
    fn daemon_reload(&mut self) -> io::Result<()>;
    fn enable(&mut self) -> io::Result<()>;
    fn restart(&mut self) -> io::Result<()>;
    /// Returns `Some(state)` if systemd reports the service already entered `failed` state.
    fn failed_state(&mut self) -> Option<String>;
}

struct SystemdControl {
    systemctl: PathBuf,
}

impl SystemdControl {
    fn run(&self, stage: &str, args: &[&str]) -> io::Result<()> {
        let out = Command::new(&self.systemctl).args(args).output()?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let detail = if stderr.is_empty() {
            format!("exit status {}", out.status)
        } else {
            stderr
        };
        Err(io::Error::other(format!(
            "{stage} failed: {detail} (inspect: journalctl -u {SERVICE_NAME} -n 50 --no-pager)"
        )))
    }
}

impl ServiceControl for SystemdControl {
    fn daemon_reload(&mut self) -> io::Result<()> {
        self.run("systemctl daemon-reload", &["daemon-reload"])
    }

    fn enable(&mut self) -> io::Result<()> {
        self.run("systemctl enable", &["enable", SERVICE_NAME])
    }

    fn restart(&mut self) -> io::Result<()> {
        self.run("systemctl restart", &["restart", SERVICE_NAME])
    }

    fn failed_state(&mut self) -> Option<String> {
        let out = Command::new(&self.systemctl)
            .args(["show", "-p", "ActiveState", "-p", "SubState", SERVICE_NAME])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        if text.contains("ActiveState=failed") || text.contains("SubState=auto-restart") {
            return Some(text.trim().replace('\n', ", "));
        }
        None
    }
}

fn activate_and_verify_service(
    service: &mut dyn ServiceControl,
    expected_build: &str,
    timeout: Duration,
    poll_interval: Duration,
    mut probe: impl FnMut() -> HelperStatus,
) -> io::Result<HelperStatus> {
    service.daemon_reload()?;
    service.enable()?;
    service.restart()?;

    let deadline = Instant::now() + timeout;
    let last_status: HelperStatus;

    loop {
        let st = probe();
        let build_matches = st
            .running_build
            .as_deref()
            .is_some_and(|b| b == expected_build);
        if st.helper_running && st.ebpf_ready && build_matches {
            return Ok(st);
        }

        if let Some(failed) = service.failed_state() {
            let reason = st
                .reason
                .as_deref()
                .unwrap_or("service exited before becoming eBPF-ready");
            return Err(io::Error::other(format!(
                "service health verification failed: systemd reports {failed}; last status: {reason} (inspect: journalctl -u {SERVICE_NAME} -n 50 --no-pager)"
            )));
        }

        let now = Instant::now();
        if now >= deadline {
            last_status = st;
            break;
        }
        thread::sleep(poll_interval.min(deadline - now));
    }

    let detail = if last_status.helper_running && !last_status.ebpf_ready {
        format!(
            "helper running but ebpf_ready=false ({})",
            last_status.reason.as_deref().unwrap_or("unknown reason")
        )
    } else if last_status.helper_running && last_status.ebpf_ready {
        format!(
            "running helper build mismatch (expected {expected_build}, observed {})",
            last_status
                .running_build
                .as_deref()
                .unwrap_or("<legacy/unknown>")
        )
    } else {
        last_status
            .reason
            .unwrap_or_else(|| "helper RPC not reachable".to_owned())
    };
    Err(io::Error::other(format!(
        "service health verification timed out after {}s: {detail} (inspect: journalctl -u {SERVICE_NAME} -n 50 --no-pager)",
        timeout.as_secs()
    )))
}

pub fn install() -> io::Result<()> {
    require_root()?;
    preflight_prerequisites()?;

    let current_exe = std::env::current_exe()?;
    install_binary_atomic(&current_exe, Path::new(INSTALLED_BIN_PATH), true)?;

    let obj_path = Path::new(DEFAULT_BPF_OBJ_PATH);
    compile_embedded_bpf(obj_path)?;

    let unit = format!(
        "[Unit]\n\
         Description=Retty optional Linux cgroup v2 eBPF transparent network helper\n\
         After=network.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={INSTALLED_BIN_PATH} serve --socket {DEFAULT_HELPER_SOCKET} --cgroup-root {DEFAULT_CGROUP_ROOT} --bpf-obj {DEFAULT_BPF_OBJ_PATH}\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         RuntimeDirectory=retty-net-helper\n\
         RuntimeDirectoryMode=0755\n\
         CapabilityBoundingSet=CAP_BPF CAP_NET_ADMIN CAP_SYS_ADMIN CAP_DAC_OVERRIDE\n\
         AmbientCapabilities=CAP_BPF CAP_NET_ADMIN CAP_SYS_ADMIN CAP_DAC_OVERRIDE\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    );
    write_file_atomic(Path::new(SYSTEMD_UNIT_PATH), unit.as_bytes(), 0o644)?;

    let systemctl = find_systemctl()?;
    let mut ctl = SystemdControl { systemctl };
    let sock = Path::new(DEFAULT_HELPER_SOCKET);
    let verified = activate_and_verify_service(
        &mut ctl,
        build_id(),
        HEALTH_TIMEOUT,
        HEALTH_POLL_INTERVAL,
        || probe_status(sock),
    )?;

    let stack = if verified.ipv6_ready {
        "IPv4+IPv6 dual-stack"
    } else {
        "IPv4-only"
    };
    println!(
        "Installed and verified retty-net-helper ({DEFAULT_HELPER_SOCKET}, build {}, {stack})",
        verified.build
    );
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    require_root()?;
    if let Ok(systemctl) = find_systemctl() {
        let _ = Command::new(&systemctl)
            .args(["disable", "--now", SERVICE_NAME])
            .status();
        let _ = fs::remove_file(SYSTEMD_UNIT_PATH);
        let _ = Command::new(&systemctl).arg("daemon-reload").status();
    } else {
        let _ = fs::remove_file(SYSTEMD_UNIT_PATH);
    }
    let _ = fs::remove_file(DEFAULT_BPF_OBJ_PATH);
    let _ = fs::remove_file(DEFAULT_HELPER_SOCKET);
    let _ = fs::remove_dir(DEFAULT_CGROUP_ROOT);
    println!("Uninstalled retty-net-helper cleanly.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct FakeService {
        calls: Vec<&'static str>,
        fail_enable: bool,
        fail_restart: bool,
        failed_after_polls: Option<usize>,
        poll_count: usize,
    }

    impl FakeService {
        fn ok() -> Self {
            Self {
                calls: Vec::new(),
                fail_enable: false,
                fail_restart: false,
                failed_after_polls: None,
                poll_count: 0,
            }
        }
    }

    impl ServiceControl for FakeService {
        fn daemon_reload(&mut self) -> io::Result<()> {
            self.calls.push("daemon-reload");
            Ok(())
        }

        fn enable(&mut self) -> io::Result<()> {
            self.calls.push("enable");
            if self.fail_enable {
                Err(io::Error::other("systemctl enable failed: unit masked"))
            } else {
                Ok(())
            }
        }

        fn restart(&mut self) -> io::Result<()> {
            self.calls.push("restart");
            if self.fail_restart {
                Err(io::Error::other("systemctl restart failed: exit code 1"))
            } else {
                Ok(())
            }
        }

        fn failed_state(&mut self) -> Option<String> {
            self.poll_count += 1;
            self.failed_after_polls
                .filter(|&n| self.poll_count >= n)
                .map(|_| "ActiveState=failed, SubState=failed".to_owned())
        }
    }

    fn status_stub(
        running: bool,
        ebpf_ready: bool,
        running_build: Option<&str>,
        reason: Option<&str>,
    ) -> HelperStatus {
        HelperStatus {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            build: build_id().to_owned(),
            running_version: running.then(|| env!("CARGO_PKG_VERSION").to_owned()),
            running_build: running_build.map(str::to_owned),
            ebpf_ready,
            ipv6_ready: ebpf_ready,
            cgroup_v2: true,
            bpf_fs: true,
            socket_path: "/run/retty-net-helper/helper.sock".into(),
            helper_running: running,
            reason: reason.map(str::to_owned),
        }
    }

    #[test]
    fn issue_37_atomic_install_enforces_0755_under_restrictive_umask_and_repairs_0700() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src-helper");
        let dst = dir.path().join("bin/retty-net-helper");
        fs::write(&src, b"#!/bin/sh\necho helper\n").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o700)).unwrap();

        // Set restrictive process umask 0o077 during install to prove mode 0755 is explicit.
        let prev_umask = unsafe { libc::umask(0o077) };
        let res = install_binary_atomic(&src, &dst, false);
        unsafe { libc::umask(prev_umask) };
        res.unwrap();

        let mode = fs::metadata(&dst).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o755, "installed binary must be 0755 (got {mode:o})");
        assert_eq!(mode & 0o6000, 0, "must never set setuid/setgid");
        assert_eq!(mode & 0o0022, 0, "must never grant group/other write");

        // Re-install over an existing 0700 destination binary repairs its permissions to 0755.
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o700)).unwrap();
        install_binary_atomic(&dst, &dst, false).unwrap();
        let repaired = fs::metadata(&dst).unwrap().permissions().mode() & 0o7777;
        assert_eq!(repaired, 0o755);
    }

    #[test]
    fn issue_38_installer_verifies_delayed_health_restart_and_rejects_failures() {
        let expected = build_id();

        // 1. Delayed readiness (ready on poll #3) succeeds after explicit enable + restart.
        let mut svc = FakeService::ok();
        let mut seq = VecDeque::from([
            status_stub(false, false, None, Some("socket not ready")),
            status_stub(true, false, Some(expected), Some("loading BPF")),
            status_stub(true, true, Some(expected), None),
        ]);
        let ok = activate_and_verify_service(
            &mut svc,
            expected,
            Duration::from_secs(2),
            Duration::from_millis(5),
            || seq.pop_front().unwrap(),
        )
        .unwrap();
        assert!(ok.ebpf_ready);
        assert_eq!(svc.calls, vec!["daemon-reload", "enable", "restart"]);

        // 2. Immediate crash (`ActiveState=failed`) fails fast with journalctl hint.
        let mut crash_svc = FakeService::ok();
        crash_svc.failed_after_polls = Some(1);
        let err = activate_and_verify_service(
            &mut crash_svc,
            expected,
            Duration::from_secs(5),
            Duration::from_millis(5),
            || status_stub(false, false, None, Some("connection refused")),
        )
        .unwrap_err();
        assert!(err.to_string().contains("ActiveState=failed"));
        assert!(
            err.to_string()
                .contains("journalctl -u retty-net-helper.service")
        );

        // 3. Stale old running build fails upgrade verification (never reports false upgrade).
        let mut stale_svc = FakeService::ok();
        let err = activate_and_verify_service(
            &mut stale_svc,
            expected,
            Duration::from_millis(40),
            Duration::from_millis(5),
            || status_stub(true, true, Some("1.0.0+helper.1+old"), None),
        )
        .unwrap_err();
        assert!(err.to_string().contains("build mismatch"));

        // 4. Helper running with `ebpf_ready: false` times out with non-zero error.
        let mut not_ready_svc = FakeService::ok();
        let err = activate_and_verify_service(
            &mut not_ready_svc,
            expected,
            Duration::from_millis(30),
            Duration::from_millis(5),
            || status_stub(true, false, Some(expected), Some("attach failed")),
        )
        .unwrap_err();
        assert!(err.to_string().contains("ebpf_ready=false"));

        // 5. systemctl enable / restart errors abort immediately without claiming success.
        let mut fail_en = FakeService::ok();
        fail_en.fail_enable = true;
        assert!(
            activate_and_verify_service(
                &mut fail_en,
                expected,
                Duration::from_millis(20),
                Duration::from_millis(5),
                || status_stub(true, true, Some(expected), None),
            )
            .is_err()
        );
        assert_eq!(fail_en.calls, vec!["daemon-reload", "enable"]);

        let mut fail_rs = FakeService::ok();
        fail_rs.fail_restart = true;
        assert!(
            activate_and_verify_service(
                &mut fail_rs,
                expected,
                Duration::from_millis(20),
                Duration::from_millis(5),
                || status_stub(true, true, Some(expected), None),
            )
            .is_err()
        );
        assert_eq!(fail_rs.calls, vec!["daemon-reload", "enable", "restart"]);
    }

    #[test]
    fn issue_36_and_33_embedded_bpf_compiles_with_valid_dual_stack_elf_sections() {
        if find_clang().is_err() || !Path::new("/usr/include/linux/bpf.h").is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let obj = dir.path().join("retty_cgroup_redirect.o");
        compile_embedded_bpf(&obj).expect("embedded BPF C must compile cleanly with -Wall -Werror");
        assert!(obj.is_file());

        if let Ok(out) = Command::new("readelf").args(["-SW"]).arg(&obj).output()
            && out.status.success()
        {
            let sections = String::from_utf8_lossy(&out.stdout);
            for expected_sec in [
                "sockops",
                "cgroup/connect4",
                "cgroup/sendmsg4",
                "cgroup/recvmsg4",
                "cgroup/connect6",
                "cgroup/sendmsg6",
                "cgroup/recvmsg6",
            ] {
                assert!(
                    sections.contains(expected_sec),
                    "compiled BPF ELF missing required section `{expected_sec}`:\n{sections}"
                );
            }
            assert!(
                !sections.contains("cgroup/sock_ops"),
                "compiled BPF ELF must never regress to invalid section `cgroup/sock_ops`"
            );
        }
    }
}
