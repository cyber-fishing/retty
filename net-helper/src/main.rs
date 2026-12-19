//! Optional, isolated Linux cgroup v2 eBPF transparent network helper (`retty-net-helper`).
//!
//! Commands:
//! - `retty-net-helper serve [--socket PATH] [--cgroup-root PATH] [--bpf-obj PATH] [--mock-bpf]`
//! - `retty-net-helper install` (requires root; compiles, restarts & health-checks systemd helper)
//! - `retty-net-helper uninstall` (requires root; removes systemd unit & pinned BPF state)
//! - `retty-net-helper status [--json] [--socket PATH]`
//! - `retty-net-helper --version`

#[cfg(any(target_os = "linux", test))]
mod protocol;

#[cfg(target_os = "linux")]
mod bpf_maps;
#[cfg(target_os = "linux")]
mod install;
#[cfg(target_os = "linux")]
mod server;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("retty-net-helper is only supported on Linux (cgroup v2 eBPF).");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(err) = run_linux() {
        eprintln!("retty-net-helper: {err}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
fn run_linux() -> std::io::Result<()> {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use bpf_maps::{BpfBackend, KernelBpfBackend, MockBpfBackend};
    use protocol::{
        DEFAULT_BPF_OBJ_PATH, DEFAULT_BPF_PIN_DIR, DEFAULT_CGROUP_ROOT, DEFAULT_HELPER_SOCKET,
        build_id,
    };
    use server::HelperServer;

    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        eprintln!(
            "usage: retty-net-helper <serve|install|uninstall|status|--version> [options]\n\
             \n\
             Optional Linux cgroup v2 eBPF transparent network driver for Retty.\n\
             Never changes global iptables or /etc/resolv.conf; scoped to {DEFAULT_CGROUP_ROOT}."
        );
        return Ok(());
    };

    match cmd.as_str() {
        "--version" | "-V" | "version" => {
            println!(
                "retty-net-helper {} ({})",
                env!("CARGO_PKG_VERSION"),
                build_id()
            );
            Ok(())
        }
        "install" => install::install(),
        "uninstall" => install::uninstall(),
        "status" => {
            let mut json = false;
            let mut socket = PathBuf::from(DEFAULT_HELPER_SOCKET);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--json" => json = true,
                    "--socket" => {
                        socket = PathBuf::from(args.next().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "--socket requires a path",
                            )
                        })?);
                    }
                    other => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("unknown status flag: {other}"),
                        ));
                    }
                }
            }
            let st = install::probe_status(&socket);
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&st).map_err(std::io::Error::other)?
                );
            } else {
                println!("version: {}", st.version);
                println!("build: {}", st.build);
                if let Some(rv) = &st.running_version {
                    println!("running_version: {rv}");
                }
                if let Some(rb) = &st.running_build {
                    println!("running_build: {rb}");
                }
                println!("ebpf_ready: {}", st.ebpf_ready);
                println!("ipv6_ready: {}", st.ipv6_ready);
                println!("helper_running: {}", st.helper_running);
                println!("cgroup_v2: {}", st.cgroup_v2);
                println!("bpf_fs: {}", st.bpf_fs);
                println!("socket: {}", st.socket_path);
                if let Some(reason) = st.reason {
                    println!("reason: {reason}");
                }
            }
            Ok(())
        }
        "serve" => {
            let mut socket = PathBuf::from(DEFAULT_HELPER_SOCKET);
            let mut cgroup_root = PathBuf::from(DEFAULT_CGROUP_ROOT);
            let mut bpf_obj = PathBuf::from(DEFAULT_BPF_OBJ_PATH);
            let mut pin_dir = PathBuf::from(DEFAULT_BPF_PIN_DIR);
            let mut mock_bpf = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--socket" => {
                        socket = PathBuf::from(args.next().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "--socket requires a path",
                            )
                        })?);
                    }
                    "--cgroup-root" => {
                        cgroup_root = PathBuf::from(args.next().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "--cgroup-root requires a path",
                            )
                        })?);
                    }
                    "--bpf-obj" => {
                        bpf_obj = PathBuf::from(args.next().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "--bpf-obj requires a path",
                            )
                        })?);
                    }
                    "--pin-dir" => {
                        pin_dir = PathBuf::from(args.next().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "--pin-dir requires a path",
                            )
                        })?);
                    }
                    "--mock-bpf" => mock_bpf = true,
                    other => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("unknown serve flag: {other}"),
                        ));
                    }
                }
            }

            let backend: Arc<dyn BpfBackend> = if mock_bpf {
                Arc::new(MockBpfBackend::default())
            } else {
                Arc::new(KernelBpfBackend::load_and_attach(
                    &bpf_obj,
                    &pin_dir,
                    &cgroup_root,
                )?)
            };
            let stop = Arc::new(AtomicBool::new(false));
            let server = Arc::new(HelperServer::new(socket, cgroup_root, !mock_bpf, backend));
            server.run(stop)
        }
        other => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "unknown subcommand '{other}' (expected serve|install|uninstall|status|--version)"
            ),
        )),
    }
}
