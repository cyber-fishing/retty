//! Linux BPF map backend (`bpf(2)` direct map syscalls + `bpftool` lifecycle) and
//! in-memory mock backend for unprivileged end-to-end testing.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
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

pub const AF_INET_VAL: u16 = 2;
pub const AF_INET6_VAL: u16 = 10;
pub const RETTY_CG_FLAG_BLOCK_IPV6: u32 = 1;

/// Declarative mapping between a cgroup attach hook and the pinned program filenames
/// produced by different `bpftool` / `libbpf` generations:
/// - `bpftool >= 5.18` (modern libbpf): pins by C function name (`retty_connect4`, `retty_sock_ops`)
/// - `bpftool <= 5.17` (e.g. Ubuntu 22.04 `bpftool v5.15`): pins by sanitized ELF section name
///   (`cgroup_connect4`, `sockops`)
/// - Hierarchical libbpf fallback: nested section path (`cgroup/connect4`)
#[derive(Clone, Copy, Debug)]
struct HookSpec {
    attach_type: &'static str,
    prog_name: &'static str,
    section_pin_flat: &'static str,
    section_pin_nested: Option<&'static str>,
}

const REQUIRED_IPV4_HOOKS: [HookSpec; 4] = [
    HookSpec {
        attach_type: "connect4",
        prog_name: "retty_connect4",
        section_pin_flat: "cgroup_connect4",
        section_pin_nested: Some("cgroup/connect4"),
    },
    HookSpec {
        attach_type: "sock_ops",
        prog_name: "retty_sock_ops",
        section_pin_flat: "sockops",
        section_pin_nested: None,
    },
    HookSpec {
        attach_type: "sendmsg4",
        prog_name: "retty_sendmsg4",
        section_pin_flat: "cgroup_sendmsg4",
        section_pin_nested: Some("cgroup/sendmsg4"),
    },
    HookSpec {
        attach_type: "recvmsg4",
        prog_name: "retty_recvmsg4",
        section_pin_flat: "cgroup_recvmsg4",
        section_pin_nested: Some("cgroup/recvmsg4"),
    },
];

const IPV6_HOOKS: [HookSpec; 3] = [
    HookSpec {
        attach_type: "connect6",
        prog_name: "retty_connect6",
        section_pin_flat: "cgroup_connect6",
        section_pin_nested: Some("cgroup/connect6"),
    },
    HookSpec {
        attach_type: "sendmsg6",
        prog_name: "retty_sendmsg6",
        section_pin_flat: "cgroup_sendmsg6",
        section_pin_nested: Some("cgroup/sendmsg6"),
    },
    HookSpec {
        attach_type: "recvmsg6",
        prog_name: "retty_recvmsg6",
        section_pin_flat: "cgroup_recvmsg6",
        section_pin_nested: Some("cgroup/recvmsg6"),
    },
];

fn resolve_pinned_prog(pin_dir: &Path, spec: &HookSpec) -> Option<PathBuf> {
    let by_name = pin_dir.join(spec.prog_name);
    if by_name.exists() {
        return Some(by_name);
    }
    let by_section_flat = pin_dir.join(spec.section_pin_flat);
    if by_section_flat.exists() {
        return Some(by_section_flat);
    }
    if let Some(nested) = spec.section_pin_nested {
        let by_section_nested = pin_dir.join(nested);
        if by_section_nested.exists() {
            return Some(by_section_nested);
        }
    }
    None
}

fn list_pin_dir_entries(pin_dir: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(pin_dir) else {
        return "<unreadable>".to_owned();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names.join(", ")
}

/// Matches `struct retty_cg_cfg` in `bpf/retty_cgroup_redirect.c`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CgroupCfg {
    pub bridge_port: u16,
    pub dns_port: u16,
    pub bridge6_port: u16,
    pub dns6_port: u16,
    pub flags: u32,
    pub _pad: u32,
}

/// Matches `struct retty_orig_dst` in `bpf/retty_cgroup_redirect.c` (32 bytes, zero implicit padding).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OrigDstRecord {
    pub addr: [u32; 4],
    pub port_be: u16,
    pub family: u16,
    pub _pad: u32,
    pub cgroup_id: u64,
}

impl OrigDstRecord {
    pub fn to_socket_addr(self) -> Option<SocketAddr> {
        let port = u16::from_be(self.port_be);
        match self.family {
            AF_INET_VAL => Some(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(u32::from_be(self.addr[0])),
                port,
            ))),
            AF_INET6_VAL => {
                let mut octets = [0u8; 16];
                for (idx, word) in self.addr.iter().enumerate() {
                    // Kernel stores the IPv6 address words in network byte order in memory.
                    octets[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_ne_bytes());
                }
                let v6 = Ipv6Addr::from(octets);
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    Some(SocketAddr::V4(SocketAddrV4::new(mapped, port)))
                } else {
                    Some(SocketAddr::V6(SocketAddrV6::new(v6, port, 0, 0)))
                }
            }
            _ => None,
        }
    }
}

pub fn sport_map_key(family: u16, client_port: u16) -> u64 {
    (u64::from(family) << 32) | u64::from(client_port)
}

/// Abstract BPF map + cgroup backend so unit/integration tests run without root.
pub trait BpfBackend: Send + Sync {
    fn is_ready(&self) -> bool;
    fn is_ipv6_ready(&self) -> bool;
    fn upsert_cgroup(&self, cgroup_id: u64, cfg: CgroupCfg) -> io::Result<()>;
    fn delete_cgroup(&self, cgroup_id: u64) -> io::Result<()>;
    fn take_orig_dst(
        &self,
        family: Option<u8>,
        client_port: u16,
    ) -> io::Result<Option<(SocketAddr, u64)>>;
}

/// Pure in-memory mock backend for unprivileged RPC / daemon integration testing.
pub struct MockBpfBackend {
    pub ready: bool,
    pub ipv6_ready: bool,
    pub cgroups: Mutex<HashMap<u64, CgroupCfg>>,
    pub orig_dsts: Mutex<HashMap<(u16, u16), (SocketAddr, u64)>>,
}

impl Default for MockBpfBackend {
    fn default() -> Self {
        Self {
            ready: true,
            ipv6_ready: true,
            cgroups: Mutex::new(HashMap::new()),
            orig_dsts: Mutex::new(HashMap::new()),
        }
    }
}

#[cfg(test)]
impl MockBpfBackend {
    pub fn insert_orig_dst(&self, client_port: u16, dst: SocketAddr, cgroup_id: u64) {
        let family = match dst.ip() {
            std::net::IpAddr::V4(_) => AF_INET_VAL,
            std::net::IpAddr::V6(_) => AF_INET6_VAL,
        };
        self.orig_dsts
            .lock()
            .unwrap()
            .insert((family, client_port), (dst, cgroup_id));
    }
}

impl BpfBackend for MockBpfBackend {
    fn is_ready(&self) -> bool {
        self.ready
    }

    fn is_ipv6_ready(&self) -> bool {
        self.ready && self.ipv6_ready
    }

    fn upsert_cgroup(&self, cgroup_id: u64, cfg: CgroupCfg) -> io::Result<()> {
        self.cgroups.lock().unwrap().insert(cgroup_id, cfg);
        Ok(())
    }

    fn delete_cgroup(&self, cgroup_id: u64) -> io::Result<()> {
        self.cgroups.lock().unwrap().remove(&cgroup_id);
        Ok(())
    }

    fn take_orig_dst(
        &self,
        family: Option<u8>,
        client_port: u16,
    ) -> io::Result<Option<(SocketAddr, u64)>> {
        let mut guard = self.orig_dsts.lock().unwrap();
        match family {
            Some(4) => Ok(guard.remove(&(AF_INET_VAL, client_port))),
            Some(6) => Ok(guard.remove(&(AF_INET6_VAL, client_port))),
            _ => Ok(guard
                .remove(&(AF_INET_VAL, client_port))
                .or_else(|| guard.remove(&(AF_INET6_VAL, client_port)))),
        }
    }
}

/// Real Linux kernel eBPF backend using `bpftool` for one-time program load/attach
/// and direct `bpf(2)` syscalls for microsecond map reads/writes.
pub struct KernelBpfBackend {
    pin_dir: PathBuf,
    cgroup_root: PathBuf,
    cgroup_cfg_fd: RawFd,
    sport_orig_dst_fd: RawFd,
    ipv6_ready: bool,
}

impl KernelBpfBackend {
    /// Loads `obj_path`, pins maps under `pin_dir`, attaches cgroup hooks strictly to
    /// `cgroup_root`, and opens pinned map FDs via `bpf(BPF_OBJ_GET)`.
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

        for spec in REQUIRED_IPV4_HOOKS {
            let Some(pinned_prog) = resolve_pinned_prog(pin_dir, &spec) else {
                let _ = detach_hooks(&bpftool, cgroup_root, pin_dir, &REQUIRED_IPV4_HOOKS);
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "pinned BPF program missing for hook {} (tried {}, {}; pin dir {} contains: [{}])",
                        spec.attach_type,
                        spec.prog_name,
                        spec.section_pin_flat,
                        pin_dir.display(),
                        list_pin_dir_entries(pin_dir)
                    ),
                ));
            };
            if let Err(err) = attach_one(&bpftool, cgroup_root, spec.attach_type, &pinned_prog) {
                let _ = detach_hooks(&bpftool, cgroup_root, pin_dir, &REQUIRED_IPV4_HOOKS);
                return Err(err);
            }
        }

        // Attach IPv6 hooks; if the host kernel disables IPv6 cgroup hooks, cleanly detach
        // any partial IPv6 hooks and report `ipv6_ready = false` rather than faking dual-stack.
        let mut ipv6_ready = true;
        for spec in IPV6_HOOKS {
            let Some(pinned_prog) = resolve_pinned_prog(pin_dir, &spec) else {
                let _ = detach_hooks(&bpftool, cgroup_root, pin_dir, &IPV6_HOOKS);
                ipv6_ready = false;
                break;
            };
            if attach_one(&bpftool, cgroup_root, spec.attach_type, &pinned_prog).is_err() {
                let _ = detach_hooks(&bpftool, cgroup_root, pin_dir, &IPV6_HOOKS);
                ipv6_ready = false;
                break;
            }
        }

        let cgroup_cfg_fd = match bpf_obj_get(&pin_dir.join("cgroup_cfg")) {
            Ok(fd) => fd,
            Err(err) => {
                let _ = detach_all(&bpftool, cgroup_root, pin_dir);
                return Err(err);
            }
        };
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
            ipv6_ready,
        })
    }

    fn take_by_family(
        &self,
        family: u16,
        client_port: u16,
    ) -> io::Result<Option<(SocketAddr, u64)>> {
        let key = sport_map_key(family, client_port);
        let Some(rec) = bpf_map_lookup::<u64, OrigDstRecord>(self.sport_orig_dst_fd, &key)? else {
            return Ok(None);
        };
        let _ = bpf_map_delete(self.sport_orig_dst_fd, &key);
        Ok(rec.to_socket_addr().map(|addr| (addr, rec.cgroup_id)))
    }
}

impl BpfBackend for KernelBpfBackend {
    fn is_ready(&self) -> bool {
        self.cgroup_cfg_fd >= 0 && self.sport_orig_dst_fd >= 0
    }

    fn is_ipv6_ready(&self) -> bool {
        self.is_ready() && self.ipv6_ready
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

    fn take_orig_dst(
        &self,
        family: Option<u8>,
        client_port: u16,
    ) -> io::Result<Option<(SocketAddr, u64)>> {
        match family {
            Some(4) => self.take_by_family(AF_INET_VAL, client_port),
            Some(6) => self.take_by_family(AF_INET6_VAL, client_port),
            _ => {
                if let Some(found) = self.take_by_family(AF_INET_VAL, client_port)? {
                    return Ok(Some(found));
                }
                self.take_by_family(AF_INET6_VAL, client_port)
            }
        }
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

fn attach_one(
    bpftool: &Path,
    cgroup_root: &Path,
    hook: &str,
    pinned_prog: &Path,
) -> io::Result<()> {
    run_checked(
        Command::new(bpftool)
            .arg("cgroup")
            .arg("attach")
            .arg(cgroup_root)
            .arg(hook)
            .arg("pinned")
            .arg(pinned_prog)
            .arg("multi"),
        &format!("bpftool cgroup attach {hook}"),
    )
}

fn detach_hooks(
    bpftool: &Path,
    cgroup_root: &Path,
    pin_dir: &Path,
    hooks: &[HookSpec],
) -> io::Result<()> {
    for spec in hooks {
        if let Some(pinned_prog) = resolve_pinned_prog(pin_dir, spec) {
            let _ = Command::new(bpftool)
                .arg("cgroup")
                .arg("detach")
                .arg(cgroup_root)
                .arg(spec.attach_type)
                .arg("pinned")
                .arg(&pinned_prog)
                .status();
        }
    }
    Ok(())
}

fn detach_all(bpftool: &Path, cgroup_root: &Path, pin_dir: &Path) -> io::Result<()> {
    let _ = detach_hooks(bpftool, cgroup_root, pin_dir, &IPV6_HOOKS);
    detach_hooks(bpftool, cgroup_root, pin_dir, &REQUIRED_IPV4_HOOKS)
}

pub fn find_bpftool() -> io::Result<PathBuf> {
    for candidate in [
        "/usr/sbin/bpftool",
        "/sbin/bpftool",
        "/usr/bin/bpftool",
        "/usr/local/sbin/bpftool",
        "/usr/local/bin/bpftool",
    ] {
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

/// Runs `bpftool --version` to reject broken distro wrapper scripts (e.g. Ubuntu
/// `linux-tools-common` without the matching `linux-tools-$(uname -r)` package).
pub fn verify_bpftool(bpftool: &Path) -> io::Result<()> {
    run_checked(
        Command::new(bpftool).arg("--version"),
        &format!("{} --version", bpftool.display()),
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orig_dst_record_decodes_ipv4_ipv6_and_ipv4_mapped_ipv6() {
        assert_eq!(std::mem::size_of::<CgroupCfg>(), 16);
        assert_eq!(std::mem::size_of::<OrigDstRecord>(), 32);

        let v4 = OrigDstRecord {
            addr: [u32::from(Ipv4Addr::new(198, 18, 0, 5)).to_be(), 0, 0, 0],
            port_be: 443u16.to_be(),
            family: AF_INET_VAL,
            _pad: 0,
            cgroup_id: 77,
        };
        assert_eq!(
            v4.to_socket_addr(),
            Some(SocketAddr::from(([198, 18, 0, 5], 443)))
        );

        let ip6: Ipv6Addr = "2001:2:0:7e77::1".parse().unwrap();
        let octets = ip6.octets();
        let words = [
            u32::from_ne_bytes(octets[0..4].try_into().unwrap()),
            u32::from_ne_bytes(octets[4..8].try_into().unwrap()),
            u32::from_ne_bytes(octets[8..12].try_into().unwrap()),
            u32::from_ne_bytes(octets[12..16].try_into().unwrap()),
        ];
        let v6 = OrigDstRecord {
            addr: words,
            port_be: 8443u16.to_be(),
            family: AF_INET6_VAL,
            _pad: 0,
            cgroup_id: 88,
        };
        assert_eq!(
            v6.to_socket_addr(),
            Some(SocketAddr::V6(SocketAddrV6::new(ip6, 8443, 0, 0)))
        );

        // IPv4-mapped IPv6 unwraps cleanly to canonical IPv4 SocketAddr.
        let mapped: Ipv6Addr = "::ffff:198.18.0.9".parse().unwrap();
        let mo = mapped.octets();
        let mwords = [
            u32::from_ne_bytes(mo[0..4].try_into().unwrap()),
            u32::from_ne_bytes(mo[4..8].try_into().unwrap()),
            u32::from_ne_bytes(mo[8..12].try_into().unwrap()),
            u32::from_ne_bytes(mo[12..16].try_into().unwrap()),
        ];
        let mv6 = OrigDstRecord {
            addr: mwords,
            port_be: 443u16.to_be(),
            family: AF_INET6_VAL,
            _pad: 0,
            cgroup_id: 99,
        };
        assert_eq!(
            mv6.to_socket_addr(),
            Some(SocketAddr::from(([198, 18, 0, 9], 443)))
        );

        // Distinct IPv4/IPv6 keys never collide on identical ephemeral port.
        assert_ne!(
            sport_map_key(AF_INET_VAL, 54321),
            sport_map_key(AF_INET6_VAL, 54321)
        );
    }

    #[test]
    fn resolve_pinned_prog_supports_modern_and_bpftool_515_layouts() {
        // 1. Modern bpftool (>= 5.18 / 6.x / 7.x): pins by C function name.
        let modern_dir = tempfile::tempdir().unwrap();
        for spec in REQUIRED_IPV4_HOOKS.iter().chain(IPV6_HOOKS.iter()) {
            std::fs::write(modern_dir.path().join(spec.prog_name), b"").unwrap();
        }
        for spec in REQUIRED_IPV4_HOOKS.iter().chain(IPV6_HOOKS.iter()) {
            assert_eq!(
                resolve_pinned_prog(modern_dir.path(), spec),
                Some(modern_dir.path().join(spec.prog_name))
            );
        }

        // 2. Ubuntu 22.04 / Linux 5.15 (bpftool v5.15): pins by sanitized ELF section name.
        let v515_dir = tempfile::tempdir().unwrap();
        for fname in [
            "cgroup_connect4",
            "sockops",
            "cgroup_sendmsg4",
            "cgroup_recvmsg4",
            "cgroup_connect6",
            "cgroup_sendmsg6",
            "cgroup_recvmsg6",
        ] {
            std::fs::write(v515_dir.path().join(fname), b"").unwrap();
        }
        for spec in REQUIRED_IPV4_HOOKS.iter().chain(IPV6_HOOKS.iter()) {
            assert_eq!(
                resolve_pinned_prog(v515_dir.path(), spec),
                Some(v515_dir.path().join(spec.section_pin_flat))
            );
        }

        // 3. Nested section path fallback (`cgroup/connect4`, etc.).
        let nested_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nested_dir.path().join("cgroup")).unwrap();
        std::fs::write(nested_dir.path().join("cgroup/connect4"), b"").unwrap();
        assert_eq!(
            resolve_pinned_prog(nested_dir.path(), &REQUIRED_IPV4_HOOKS[0]),
            Some(nested_dir.path().join("cgroup/connect4"))
        );

        // 4. Function name takes precedence if both exist; absent returns None.
        let mixed_dir = tempfile::tempdir().unwrap();
        std::fs::write(mixed_dir.path().join("cgroup_connect4"), b"").unwrap();
        std::fs::write(mixed_dir.path().join("retty_connect4"), b"").unwrap();
        assert_eq!(
            resolve_pinned_prog(mixed_dir.path(), &REQUIRED_IPV4_HOOKS[0]),
            Some(mixed_dir.path().join("retty_connect4"))
        );
        assert_eq!(
            resolve_pinned_prog(mixed_dir.path(), &REQUIRED_IPV4_HOOKS[1]),
            None
        );
    }

    #[test]
    fn verify_bpftool_rejects_failing_wrapper_script() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("fake-bpftool-bad");
        std::fs::write(
            &bad,
            "#!/bin/sh\necho 'WARNING: bpftool not found for kernel 5.15' >&2\nexit 2\n",
        )
        .unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = verify_bpftool(&bad).unwrap_err();
        assert!(
            err.to_string()
                .contains("bpftool not found for kernel 5.15")
        );

        let good = dir.path().join("fake-bpftool-good");
        std::fs::write(&good, "#!/bin/sh\necho 'bpftool v5.15.189'\n").unwrap();
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
        verify_bpftool(&good).unwrap();
    }
}
