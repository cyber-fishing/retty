//! Linux BPF map backend (`bpf(2)` direct map syscalls + `bpftool` lifecycle) and
//! in-memory mock backend for unprivileged end-to-end testing.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

// Stable Linux UAPI `enum bpf_cmd` constants (`<linux/bpf.h>`).
const BPF_MAP_LOOKUP_ELEM: libc::c_long = 1;
const BPF_MAP_UPDATE_ELEM: libc::c_long = 2;
const BPF_MAP_DELETE_ELEM: libc::c_long = 3;
const BPF_OBJ_GET: libc::c_long = 7;

const BPF_ANY: u64 = 0;

/// Matches `struct retty_cg_cfg` in `bpf/retty_cgroup_redirect.c`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CgroupCfg {
    pub bridge_port: u16,
    pub dns_port: u16,
    pub flags: u32,
}

/// Matches `struct retty_orig_dst` in `bpf/retty_cgroup_redirect.c`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OrigDstRecord {
    pub ipv4_be: u32,
    pub port_be: u16,
    pub family: u16,
}

impl OrigDstRecord {
    pub fn to_socket_addr_v4(self) -> SocketAddrV4 {
        SocketAddrV4::new(
            Ipv4Addr::from(u32::from_be(self.ipv4_be)),
            u16::from_be(self.port_be),
        )
    }
}

/// Abstract BPF map + cgroup backend so unit/integration tests run without root.
pub trait BpfBackend: Send + Sync {
    fn is_ready(&self) -> bool;
    fn upsert_cgroup(&self, cgroup_id: u64, cfg: CgroupCfg) -> io::Result<()>;
    fn delete_cgroup(&self, cgroup_id: u64) -> io::Result<()>;
    fn take_orig_dst(&self, client_port: u16) -> io::Result<Option<SocketAddrV4>>;
}

/// Pure in-memory mock backend for unprivileged RPC / daemon integration testing.
#[derive(Default)]
pub struct MockBpfBackend {
    pub cgroups: Mutex<HashMap<u64, CgroupCfg>>,
    pub orig_dsts: Mutex<HashMap<u16, SocketAddrV4>>,
}

impl BpfBackend for MockBpfBackend {
    fn is_ready(&self) -> bool {
        true
    }

    fn upsert_cgroup(&self, cgroup_id: u64, cfg: CgroupCfg) -> io::Result<()> {
        self.cgroups.lock().unwrap().insert(cgroup_id, cfg);
        Ok(())
    }

    fn delete_cgroup(&self, cgroup_id: u64) -> io::Result<()> {
        self.cgroups.lock().unwrap().remove(&cgroup_id);
        Ok(())
    }

    fn take_orig_dst(&self, client_port: u16) -> io::Result<Option<SocketAddrV4>> {
        Ok(self.orig_dsts.lock().unwrap().remove(&client_port))
    }
}

/// Real Linux kernel eBPF backend using `bpftool` for one-time program load/attach
/// and direct `bpf(2)` syscalls for microsecond map reads/writes.
pub struct KernelBpfBackend {
    pin_dir: PathBuf,
    cgroup_root: PathBuf,
    cgroup_cfg_fd: RawFd,
    sport_orig_dst_fd: RawFd,
}

impl KernelBpfBackend {
    /// Loads `obj_path`, pins maps under `pin_dir`, attaches the 4 cgroup hooks strictly
    /// to `cgroup_root`, and opens pinned map FDs via `bpf(BPF_OBJ_GET)`.
    pub fn load_and_attach(
        obj_path: &Path,
        pin_dir: &Path,
        cgroup_root: &Path,
    ) -> io::Result<Self> {
        if !obj_path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("eBPF object missing at {}", obj_path.display()),
            ));
        }
        std::fs::create_dir_all(cgroup_root)?;
        // Clean stale pin dir from any prior unclean crash before fresh loadall.
        let _ = std::fs::remove_dir_all(pin_dir);
        std::fs::create_dir_all(pin_dir)?;

        let bpftool = find_bpftool()?;
        run_checked(
            Command::new(&bpftool)
                .arg("prog")
                .arg("loadall")
                .arg(obj_path)
                .arg(pin_dir)
                .arg("pinmaps")
                .arg(pin_dir),
            "bpftool prog loadall",
        )?;

        for (hook, prog_name) in [
            ("connect4", "retty_connect4"),
            ("sock_ops", "retty_sock_ops"),
            ("sendmsg4", "retty_sendmsg4"),
            ("recvmsg4", "retty_recvmsg4"),
        ] {
            let pinned_prog = pin_dir.join(prog_name);
            if let Err(err) = run_checked(
                Command::new(&bpftool)
                    .arg("cgroup")
                    .arg("attach")
                    .arg(cgroup_root)
                    .arg(hook)
                    .arg("pinned")
                    .arg(&pinned_prog)
                    .arg("multi"),
                &format!("bpftool cgroup attach {hook}"),
            ) {
                let _ = detach_all(&bpftool, cgroup_root, pin_dir);
                return Err(err);
            }
        }

        let cgroup_cfg_fd = bpf_obj_get(&pin_dir.join("cgroup_cfg"))?;
        let sport_orig_dst_fd = match bpf_obj_get(&pin_dir.join("sport_orig_dst")) {
            Ok(fd) => fd,
            Err(err) => {
                unsafe { libc::close(cgroup_cfg_fd) };
                let _ = detach_all(&bpftool, cgroup_root, pin_dir);
                return Err(err);
            }
        };

        Ok(Self {
            pin_dir: pin_dir.to_path_buf(),
            cgroup_root: cgroup_root.to_path_buf(),
            cgroup_cfg_fd,
            sport_orig_dst_fd,
        })
    }
}

impl BpfBackend for KernelBpfBackend {
    fn is_ready(&self) -> bool {
        self.cgroup_cfg_fd >= 0 && self.sport_orig_dst_fd >= 0
    }

    fn upsert_cgroup(&self, cgroup_id: u64, cfg: CgroupCfg) -> io::Result<()> {
        bpf_map_update(self.cgroup_cfg_fd, &cgroup_id, &cfg)
    }

    fn delete_cgroup(&self, cgroup_id: u64) -> io::Result<()> {
        match bpf_map_delete(self.cgroup_cfg_fd, &cgroup_id) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn take_orig_dst(&self, client_port: u16) -> io::Result<Option<SocketAddrV4>> {
        let key = u32::from(client_port);
        let Some(rec) = bpf_map_lookup::<u32, OrigDstRecord>(self.sport_orig_dst_fd, &key)? else {
            return Ok(None);
        };
        let _ = bpf_map_delete(self.sport_orig_dst_fd, &key);
        Ok(Some(rec.to_socket_addr_v4()))
    }
}

impl Drop for KernelBpfBackend {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.cgroup_cfg_fd);
            libc::close(self.sport_orig_dst_fd);
        }
        if let Ok(bpftool) = find_bpftool() {
            let _ = detach_all(&bpftool, &self.cgroup_root, &self.pin_dir);
        }
        let _ = std::fs::remove_dir_all(&self.pin_dir);
    }
}

fn detach_all(bpftool: &Path, cgroup_root: &Path, pin_dir: &Path) -> io::Result<()> {
    for (hook, prog_name) in [
        ("connect4", "retty_connect4"),
        ("sock_ops", "retty_sock_ops"),
        ("sendmsg4", "retty_sendmsg4"),
        ("recvmsg4", "retty_recvmsg4"),
    ] {
        let pinned_prog = pin_dir.join(prog_name);
        if pinned_prog.exists() {
            let _ = Command::new(bpftool)
                .arg("cgroup")
                .arg("detach")
                .arg(cgroup_root)
                .arg(hook)
                .arg("pinned")
                .arg(&pinned_prog)
                .status();
        }
    }
    Ok(())
}

pub fn find_bpftool() -> io::Result<PathBuf> {
    for candidate in ["/usr/sbin/bpftool", "/sbin/bpftool", "/usr/bin/bpftool"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "bpftool not found (install bpftool / linux-tools-common)",
    ))
}

fn run_checked(cmd: &mut Command, label: &str) -> io::Result<()> {
    let out = cmd.output()?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    Err(io::Error::other(format!("{label} failed: {stderr}")))
}

// Kernel `union bpf_attr` subsets matching Linux UAPI layout (128-byte zeroed buffer).
#[repr(C)]
struct BpfAttrObj {
    pathname: u64,
    bpf_fd: u32,
    file_flags: u32,
    _pad: [u8; 112],
}

#[repr(C)]
struct BpfAttrMapElem {
    map_fd: u32,
    _pad0: u32,
    key: u64,
    value_or_next_key: u64,
    flags: u64,
    _pad1: [u8; 96],
}

fn bpf_obj_get(path: &Path) -> io::Result<RawFd> {
    let cstr = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid BPF pin path"))?;
    let attr = BpfAttrObj {
        pathname: cstr.as_ptr() as usize as u64,
        bpf_fd: 0,
        file_flags: 0,
        _pad: [0; 112],
    };
    let rc = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_OBJ_GET,
            &attr as *const BpfAttrObj,
            std::mem::size_of::<BpfAttrObj>(),
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc as RawFd)
    }
}

fn bpf_map_update<K, V>(fd: RawFd, key: &K, value: &V) -> io::Result<()> {
    let attr = BpfAttrMapElem {
        map_fd: fd as u32,
        _pad0: 0,
        key: key as *const K as usize as u64,
        value_or_next_key: value as *const V as usize as u64,
        flags: BPF_ANY,
        _pad1: [0; 96],
    };
    let rc = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_MAP_UPDATE_ELEM,
            &attr as *const BpfAttrMapElem,
            std::mem::size_of::<BpfAttrMapElem>(),
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn bpf_map_lookup<K, V: Default>(fd: RawFd, key: &K) -> io::Result<Option<V>> {
    let mut value = V::default();
    let attr = BpfAttrMapElem {
        map_fd: fd as u32,
        _pad0: 0,
        key: key as *const K as usize as u64,
        value_or_next_key: &mut value as *mut V as usize as u64,
        flags: 0,
        _pad1: [0; 96],
    };
    let rc = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_MAP_LOOKUP_ELEM,
            &attr as *const BpfAttrMapElem,
            std::mem::size_of::<BpfAttrMapElem>(),
        )
    };
    if rc < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(err)
        }
    } else {
        Ok(Some(value))
    }
}

fn bpf_map_delete<K>(fd: RawFd, key: &K) -> io::Result<()> {
    let attr = BpfAttrMapElem {
        map_fd: fd as u32,
        _pad0: 0,
        key: key as *const K as usize as u64,
        value_or_next_key: 0,
        flags: 0,
        _pad1: [0; 96],
    };
    let rc = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_MAP_DELETE_ELEM,
            &attr as *const BpfAttrMapElem,
            std::mem::size_of::<BpfAttrMapElem>(),
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
