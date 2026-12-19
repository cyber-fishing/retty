//! Explicit opt-in installer, uninstaller, and health probe for `retty-net-helper`.
//!
//! Never invoked automatically by `retty` or `retty-daemon`: the user explicitly runs
//! `sudo retty-net-helper install` or `sudo retty-net-helper uninstall`.

#![cfg(target_os = "linux")]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::bpf_maps::find_bpftool;
use crate::protocol::{
    DEFAULT_BPF_OBJ_PATH, DEFAULT_CGROUP_ROOT, DEFAULT_HELPER_SOCKET, HelperRequest, HelperResponse,
};
use crate::server::rpc_call;

const BPF_SOURCE: &str = include_str!("../bpf/retty_cgroup_redirect.c");
const SYSTEMD_UNIT_PATH: &str = "/etc/systemd/system/retty-net-helper.service";
const INSTALLED_BIN_PATH: &str = "/usr/local/bin/retty-net-helper";

#[derive(Debug, Serialize)]
pub struct HelperStatus {
    pub ebpf_ready: bool,
    pub cgroup_v2: bool,
    pub bpf_fs: bool,
    pub socket_path: String,
    pub helper_running: bool,
    pub reason: Option<String>,
}

pub fn probe_status(socket_path: &Path) -> HelperStatus {
    let cgroup_v2 = Path::new("/sys/fs/cgroup/cgroup.controllers").exists();
    let bpf_fs = Path::new("/sys/fs/bpf").is_dir();
    let socket_str = socket_path.display().to_string();

    if !cgroup_v2 {
        return HelperStatus {
            ebpf_ready: false,
            cgroup_v2: false,
            bpf_fs,
            socket_path: socket_str,
            helper_running: false,
            reason: Some("cgroup v2 unified hierarchy not mounted at /sys/fs/cgroup".into()),
        };
    }
    if !bpf_fs {
        return HelperStatus {
            ebpf_ready: false,
            cgroup_v2,
            bpf_fs: false,
            socket_path: socket_str,
            helper_running: false,
            reason: Some("bpffs not mounted at /sys/fs/bpf".into()),
        };
    }

    match rpc_call(socket_path, &HelperRequest::Ping) {
        Ok(HelperResponse::Pong { ebpf_ready, .. }) => HelperStatus {
            ebpf_ready,
            cgroup_v2,
            bpf_fs,
            socket_path: socket_str,
            helper_running: true,
            reason: (!ebpf_ready).then(|| "helper running but BPF backend not ready".into()),
        },
        Ok(HelperResponse::Error { message }) => HelperStatus {
            ebpf_ready: false,
            cgroup_v2,
            bpf_fs,
            socket_path: socket_str,
            helper_running: true,
            reason: Some(message),
        },
        Ok(_) => HelperStatus {
            ebpf_ready: false,
            cgroup_v2,
            bpf_fs,
            socket_path: socket_str,
            helper_running: true,
            reason: Some("unexpected response from helper".into()),
        },
        Err(err) => HelperStatus {
            ebpf_ready: false,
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

fn compile_embedded_bpf(out_obj: &Path) -> io::Result<()> {
    let clang = find_clang()?;
    let tmp_dir = PathBuf::from("/tmp/retty-net-helper-build");
    fs::create_dir_all(&tmp_dir)?;
    let src_path = tmp_dir.join("retty_cgroup_redirect.c");
    fs::write(&src_path, BPF_SOURCE)?;

    if let Some(parent) = out_obj.parent() {
        fs::create_dir_all(parent)?;
    }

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
    cmd.arg("-c").arg(&src_path).arg("-o").arg(out_obj);
    let out = cmd.output()?;
    let _ = fs::remove_dir_all(&tmp_dir);
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!(
            "clang failed to compile eBPF program: {stderr}"
        )));
    }
    Ok(())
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

pub fn install() -> io::Result<()> {
    require_root()?;
    let _ = find_bpftool()?;

    let current_exe = std::env::current_exe()?;
    if current_exe != Path::new(INSTALLED_BIN_PATH) {
        fs::copy(&current_exe, INSTALLED_BIN_PATH)?;
    }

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
    fs::write(SYSTEMD_UNIT_PATH, unit)?;

    let _ = Command::new("systemctl").arg("daemon-reload").status();
    let status = Command::new("systemctl")
        .args(["enable", "--now", "retty-net-helper.service"])
        .status()?;
    if !status.success() {
        return Err(io::Error::other(
            "systemctl enable --now retty-net-helper.service failed",
        ));
    }
    println!("Installed and started retty-net-helper ({DEFAULT_HELPER_SOCKET})");
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    require_root()?;
    let _ = Command::new("systemctl")
        .args(["disable", "--now", "retty-net-helper.service"])
        .status();
    let _ = fs::remove_file(SYSTEMD_UNIT_PATH);
    let _ = Command::new("systemctl").arg("daemon-reload").status();
    let _ = fs::remove_file(DEFAULT_BPF_OBJ_PATH);
    let _ = fs::remove_file(DEFAULT_HELPER_SOCKET);
    let _ = fs::remove_dir(DEFAULT_CGROUP_ROOT);
    println!("Uninstalled retty-net-helper cleanly.");
    Ok(())
}
