//! Per-host single-flight `retty-net-helper` probe, staging, visible sudo install,
//! and post-exit health/build verification worker (#35).
//!
//! Safety & concurrency invariants:
//! - Never holds `Host::connection` mutex while waiting for the visible `sudo` terminal.
//! - Passes `sudo <staged-helper> install` strictly as process argv in `CreateSpec`,
//!   never via `session.send()`.
//! - Fences every callback with `Arc::ptr_eq`, `connection_revision`, and monotonic
//!   `operation_id` (plus `install_terminal_id` when awaiting sudo exit).
//! - Automatically invalidates pending work when switching to Env, turning share off,
//!   disconnecting, deleting the host, or switching routes.
//! - Never auto-downgrades when remote helper is newer-incompatible.
//! - Never declares success solely from sudo exit code; always runs `<staged> status --json`
//!   to verify `helper_running && ebpf_ready && running_build == expected_build`.

use super::*;
use crate::core::network_mode::NetworkShareMode;
use crate::deploy::{RemoteHelperProbe, expected_helper_build_id};
use crate::network_state::{HelperDeployStatus, HelperVersionRelation, compare_helper_builds};

pub(super) enum HelperEvent {
    Probed {
        operation_id: u64,
        connection_revision: u64,
        result: Result<RemoteHelperProbe, String>,
    },
    Staged {
        operation_id: u64,
        connection_revision: u64,
        result: Result<(PathBuf, bool), String>,
    },
    Verified {
        operation_id: u64,
        connection_revision: u64,
        was_installed: bool,
        sudo_exit_code: Option<u32>,
        result: Result<RemoteHelperProbe, String>,
    },
}

fn classify_probe(probe: &RemoteHelperProbe) -> HelperDeployStatus {
    let expected_ver = env!("CARGO_PKG_VERSION");
    let expected_build = expected_helper_build_id();
    if probe.helper_running {
        let relation = compare_helper_builds(
            probe.running_version.as_deref(),
            probe.running_build.as_deref(),
            expected_ver,
            expected_build,
        );
        if !probe.ebpf_ready {
            return HelperDeployStatus::Failed {
                reason: probe.reason.clone().unwrap_or_else(|| {
                    "retty-net-helper is running but eBPF hooks are not ready".into()
                }),
            };
        }
        return match relation {
            HelperVersionRelation::Match => HelperDeployStatus::Healthy {
                ipv6_ready: probe.ipv6_ready,
                build: probe
                    .running_build
                    .clone()
                    .unwrap_or_else(|| expected_build.to_owned()),
            },
            HelperVersionRelation::Outdated => HelperDeployStatus::Outdated {
                running: probe
                    .running_build
                    .clone()
                    .or_else(|| probe.running_version.clone()),
            },
            HelperVersionRelation::NewerIncompatible => HelperDeployStatus::NewerIncompatible {
                running: probe
                    .running_build
                    .clone()
                    .or_else(|| probe.running_version.clone())
                    .unwrap_or_else(|| "newer".into()),
            },
        };
    }
    if probe.installed {
        return HelperDeployStatus::Outdated {
            running: probe.running_build.clone(),
        };
    }
    HelperDeployStatus::Missing
}

fn classify_post_install_probe(
    probe: &RemoteHelperProbe,
    sudo_exit_code: Option<u32>,
) -> HelperDeployStatus {
    let expected_build = expected_helper_build_id();
    if probe.helper_running
        && probe.ebpf_ready
        && probe.running_build.as_deref() == Some(expected_build)
    {
        return HelperDeployStatus::Healthy {
            ipv6_ready: probe.ipv6_ready,
            build: expected_build.to_owned(),
        };
    }
    let detail = if !probe.helper_running {
        match sudo_exit_code {
            Some(code) if code != 0 => {
                format!(
                    "Install exited with code {code}; helper service is not running (Env fallback active)"
                )
            }
            _ => {
                "retty-net-helper service is not running after install (Env fallback active)".into()
            }
        }
    } else if !probe.ebpf_ready {
        probe.reason.clone().unwrap_or_else(|| {
            "retty-net-helper started but eBPF hooks are not ready (Env fallback active)".into()
        })
    } else {
        let running = probe
            .running_build
            .as_deref()
            .or(probe.running_version.as_deref())
            .unwrap_or("unknown");
        format!(
            "Running helper build ({running}) does not match expected build after install; check `systemctl status retty-net-helper`"
        )
    };
    HelperDeployStatus::Failed { reason: detail }
}

impl AppState {
    /// Probes the remote Linux host's `retty-net-helper` state in the background when
    /// the host is connected in Auto mode. Safe to call repeatedly (single-flight per host).
    pub fn probe_net_helper(&mut self, host: &str) {
        let Some(machine) = self.config.machine(host).cloned() else {
            return;
        };
        if machine.is_local()
            || !machine.remote_daemon
            || !machine.share_network
            || machine.network_share_mode != NetworkShareMode::Auto
        {
            return;
        }
        let Some(source) = self.hosts.entries.get(host).cloned() else {
            return;
        };
        let Some(platform_os) = self.hosts.platform_os(host) else {
            return;
        };
        let conn_rev = source.connection_revision.load(Ordering::Acquire);
        let entry = self.net_ui.helper.entry(host.to_owned()).or_default();
        if platform_os != "linux" {
            entry.status = HelperDeployStatus::UnsupportedPlatform;
            return;
        }
        if entry.connection_revision == conn_rev
            && matches!(
                entry.status,
                HelperDeployStatus::Probing
                    | HelperDeployStatus::Staging
                    | HelperDeployStatus::AwaitingSudo { .. }
                    | HelperDeployStatus::Verifying
            )
        {
            return;
        }
        let op_id = entry.next_operation(conn_rev);
        entry.status = HelperDeployStatus::Probing;

        let host_id = host.to_owned();
        let tx = self.hosts.tx.clone();
        let waker = self.wake.clone();
        let _ = std::thread::Builder::new()
            .name(format!("retty-helper-probe-{host_id}"))
            .spawn(move || {
                let result = (|| {
                    let slot = source
                        .connection
                        .lock()
                        .map_err(|_| tr!("host.interrupted").to_owned())?;
                    let conn = slot
                        .as_ref()
                        .ok_or_else(|| tr!("session.disconnected").to_owned())?;
                    conn.probe_remote_helper(None)
                })();
                let _ = tx.send(Update {
                    host: host_id,
                    source,
                    id: 0,
                    request: Weak::new(),
                    event: Event::Helper(HelperEvent::Probed {
                        operation_id: op_id,
                        connection_revision: conn_rev,
                        result,
                    }),
                });
                wake(&waker);
            });
    }

    /// Starts the single-flight on-demand upload + visible `sudo <staged> install`
    /// workflow for a connected Linux hosted remote in Auto mode (#35).
    pub fn install_or_update_net_helper(&mut self, host: &str) {
        let Some(machine) = self.config.machine(host).cloned() else {
            return;
        };
        if machine.is_local()
            || !machine.remote_daemon
            || !machine.share_network
            || machine.network_share_mode != NetworkShareMode::Auto
        {
            return;
        }
        let Some(source) = self.hosts.entries.get(host).cloned() else {
            return;
        };
        if self.hosts.platform_os(host) != Some("linux") {
            self.net_ui
                .helper
                .entry(host.to_owned())
                .or_default()
                .status = HelperDeployStatus::UnsupportedPlatform;
            return;
        }
        let conn_rev = source.connection_revision.load(Ordering::Acquire);
        let entry = self.net_ui.helper.entry(host.to_owned()).or_default();
        if matches!(entry.status, HelperDeployStatus::NewerIncompatible { .. }) {
            // Never auto-downgrade a newer helper (#35).
            return;
        }
        if entry.connection_revision == conn_rev
            && matches!(
                entry.status,
                HelperDeployStatus::Staging
                    | HelperDeployStatus::AwaitingSudo { .. }
                    | HelperDeployStatus::Verifying
            )
        {
            return;
        }
        entry.was_installed_before_install = matches!(
            entry.status,
            HelperDeployStatus::Outdated { .. } | HelperDeployStatus::Healthy { .. }
        );
        let op_id = entry.next_operation(conn_rev);
        entry.status = HelperDeployStatus::Staging;

        let host_id = host.to_owned();
        let tx = self.hosts.tx.clone();
        let waker = self.wake.clone();
        let _ = std::thread::Builder::new()
            .name(format!("retty-helper-stage-{host_id}"))
            .spawn(move || {
                let result = (|| {
                    let slot = source
                        .connection
                        .lock()
                        .map_err(|_| tr!("host.interrupted").to_owned())?;
                    let conn = slot
                        .as_ref()
                        .ok_or_else(|| tr!("session.disconnected").to_owned())?;
                    conn.stage_remote_helper()
                })();
                let _ = tx.send(Update {
                    host: host_id,
                    source,
                    id: 0,
                    request: Weak::new(),
                    event: Event::Helper(HelperEvent::Staged {
                        operation_id: op_id,
                        connection_revision: conn_rev,
                        result,
                    }),
                });
                wake(&waker);
            });
    }

    pub(super) fn handle_helper_event(&mut self, host: &str, source: &Shared, event: HelperEvent) {
        let valid_mode = self.config.machine(host).is_some_and(|m| {
            !m.is_local()
                && m.remote_daemon
                && m.share_network
                && m.network_share_mode == NetworkShareMode::Auto
        });
        if !valid_mode {
            return;
        }
        let live_rev = source.connection_revision.load(Ordering::Acquire);
        match event {
            HelperEvent::Probed {
                operation_id,
                connection_revision,
                result,
            } => {
                let Some(entry) = self.net_ui.helper.get_mut(host) else {
                    return;
                };
                if entry.operation_id != operation_id
                    || entry.connection_revision != connection_revision
                    || live_rev != connection_revision
                {
                    return;
                }
                entry.status = match result {
                    Ok(probe) => classify_probe(&probe),
                    Err(reason) => HelperDeployStatus::Failed { reason },
                };
            }
            HelperEvent::Staged {
                operation_id,
                connection_revision,
                result,
            } => {
                let Some(entry) = self.net_ui.helper.get_mut(host) else {
                    return;
                };
                if entry.operation_id != operation_id
                    || entry.connection_revision != connection_revision
                    || live_rev != connection_revision
                {
                    return;
                }
                match result {
                    Ok((staged_path, is_root)) => {
                        let Some(terminal_id) =
                            self.open_helper_install_terminal(host, &staged_path, is_root)
                        else {
                            if let Some(entry) = self.net_ui.helper.get_mut(host) {
                                entry.status = HelperDeployStatus::Failed {
                                    reason: "Unable to open hosted terminal for sudo install"
                                        .into(),
                                };
                            }
                            return;
                        };
                        if let Some(entry) = self.net_ui.helper.get_mut(host) {
                            entry.status = HelperDeployStatus::AwaitingSudo {
                                terminal_id,
                                staged_path,
                            };
                        }
                    }
                    Err(reason) => {
                        entry.status = HelperDeployStatus::Failed { reason };
                    }
                }
            }
            HelperEvent::Verified {
                operation_id,
                connection_revision,
                was_installed,
                sudo_exit_code,
                result,
            } => {
                let Some(entry) = self.net_ui.helper.get_mut(host) else {
                    return;
                };
                if entry.operation_id != operation_id
                    || entry.connection_revision != connection_revision
                    || live_rev != connection_revision
                {
                    return;
                }
                match result {
                    Ok(probe) => {
                        let status = classify_post_install_probe(&probe, sudo_exit_code);
                        if matches!(status, HelperDeployStatus::Healthy { .. }) {
                            if was_installed {
                                entry.helper_restart_generation =
                                    entry.helper_restart_generation.saturating_add(1);
                            }
                            entry.status = status;
                            self.acknowledge(tr!("netHelper.installedReady"));
                        } else {
                            entry.status = status;
                        }
                    }
                    Err(reason) => {
                        entry.status = HelperDeployStatus::Failed { reason };
                    }
                }
            }
        }
    }

    /// Opens a visible hosted terminal on `host`'s page running `sudo <staged> install`
    /// (or `<staged> install` when already root) strictly as process argv (#35).
    fn open_helper_install_terminal(
        &mut self,
        host: &str,
        staged_path: &Path,
        is_root: bool,
    ) -> Option<usize> {
        let machine = self.config.machine(host)?.clone();
        let page_id = if self.config.active_page().machine_id == host {
            self.config.active_page_id.clone()
        } else if let Some(page) = self.config.pages.iter().find(|p| p.machine_id == host) {
            page.id.clone()
        } else {
            let root = WorkPage::default_for(&machine);
            let id = root.id.clone();
            self.config.pages.push(root);
            id
        };
        self.select_page(&page_id);
        let page = self.config.page(&page_id)?.clone();

        let id = self.next_id;
        self.next_id += 1;
        let session = TerminalSession::pending(
            id,
            page_id.clone(),
            page.cwd.clone(),
            "sudo retty-net-helper".into(),
            None,
        );
        self.sessions.push(session);
        let view = self.pages.entry(page_id).or_default();
        view.tabs.push(id);
        view.active = Some(id);
        self.focus_requested = true;

        let custom_cmd = if is_root {
            (staged_path.to_path_buf(), vec!["install".to_owned()])
        } else {
            (
                PathBuf::from("sudo"),
                vec![
                    staged_path.to_string_lossy().into_owned(),
                    "install".to_owned(),
                ],
            )
        };
        self.connect_with_custom_command(id, custom_cmd);
        Some(id)
    }

    /// Polled on every frame tick to detect when an active `AwaitingSudo` hosted
    /// install terminal finishes and trigger post-exit staged `status --json` verification (#35).
    pub(crate) fn poll_net_helper_exits(&mut self) -> bool {
        if self.net_ui.helper.is_empty() {
            return false;
        }
        let finished: Vec<(String, PathBuf, Option<u32>)> = self
            .net_ui
            .helper
            .iter()
            .filter_map(|(host, state)| {
                let HelperDeployStatus::AwaitingSudo {
                    terminal_id,
                    staged_path,
                } = &state.status
                else {
                    return None;
                };
                match self.session(*terminal_id) {
                    None => Some((host.clone(), staged_path.clone(), None)),
                    Some(session) => match session.status() {
                        SessionStatus::Exited(code) => {
                            Some((host.clone(), staged_path.clone(), *code))
                        }
                        SessionStatus::Lost(_) | SessionStatus::Missing => {
                            Some((host.clone(), staged_path.clone(), None))
                        }
                        SessionStatus::Running
                        | SessionStatus::Connecting(_)
                        | SessionStatus::Dormant => None,
                    },
                }
            })
            .collect();

        if finished.is_empty() {
            return false;
        }
        for (host, staged_path, sudo_exit_code) in finished {
            let Some(source) = self.hosts.entries.get(&host).cloned() else {
                self.net_ui.invalidate_host(&host);
                continue;
            };
            let conn_rev = source.connection_revision.load(Ordering::Acquire);
            let Some(entry) = self.net_ui.helper.get_mut(&host) else {
                continue;
            };
            if entry.connection_revision != conn_rev {
                entry.invalidate();
                continue;
            }
            let was_installed = entry.was_installed_before_install;
            let op_id = entry.next_operation(conn_rev);
            entry.status = HelperDeployStatus::Verifying;

            let tx = self.hosts.tx.clone();
            let waker = self.wake.clone();
            let host_id = host.clone();
            let _ = std::thread::Builder::new()
                .name(format!("retty-helper-verify-{host_id}"))
                .spawn(move || {
                    let result = (|| {
                        let slot = source
                            .connection
                            .lock()
                            .map_err(|_| tr!("host.interrupted").to_owned())?;
                        let conn = slot
                            .as_ref()
                            .ok_or_else(|| tr!("session.disconnected").to_owned())?;
                        conn.probe_remote_helper(Some(&staged_path))
                    })();
                    let _ = tx.send(Update {
                        host: host_id,
                        source,
                        id: 0,
                        request: Weak::new(),
                        event: Event::Helper(HelperEvent::Verified {
                            operation_id: op_id,
                            connection_revision: conn_rev,
                            was_installed,
                            sudo_exit_code,
                            result,
                        }),
                    });
                    wake(&waker);
                });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn classify_probe_covers_missing_outdated_newer_healthy_and_unready() {
        let expected = expected_helper_build_id();

        // Missing
        assert_eq!(
            classify_probe(&RemoteHelperProbe::default()),
            HelperDeployStatus::Missing
        );

        // Healthy matching build + IPv6
        let healthy = RemoteHelperProbe {
            helper_running: true,
            ebpf_ready: true,
            ipv6_ready: true,
            installed: true,
            running_version: Some(env!("CARGO_PKG_VERSION").into()),
            running_build: Some(expected.into()),
            ..Default::default()
        };
        assert_eq!(
            classify_probe(&healthy),
            HelperDeployStatus::Healthy {
                ipv6_ready: true,
                build: expected.into()
            }
        );

        // Same semver but different build fingerprint -> Outdated!
        let same_ver_old_build = RemoteHelperProbe {
            helper_running: true,
            ebpf_ready: true,
            running_version: Some(env!("CARGO_PKG_VERSION").into()),
            running_build: Some(format!("{}+helper.2+deadbeef", env!("CARGO_PKG_VERSION"))),
            ..Default::default()
        };
        assert!(matches!(
            classify_probe(&same_ver_old_build),
            HelperDeployStatus::Outdated { .. }
        ));

        // Newer incompatible -> NEVER auto-downgrade!
        let newer = RemoteHelperProbe {
            helper_running: true,
            ebpf_ready: true,
            running_version: Some("99.0.0".into()),
            running_build: Some("99.0.0+helper.9+ffffffff".into()),
            ..Default::default()
        };
        assert!(matches!(
            classify_probe(&newer),
            HelperDeployStatus::NewerIncompatible { .. }
        ));

        // Post-install verification MUST reject sudo exit 0 when helper isn't healthy/matching!
        let dead = RemoteHelperProbe {
            helper_running: false,
            ebpf_ready: false,
            ..Default::default()
        };
        assert!(matches!(
            classify_post_install_probe(&dead, Some(0)),
            HelperDeployStatus::Failed { .. }
        ));
        assert!(matches!(
            classify_post_install_probe(&same_ver_old_build, Some(0)),
            HelperDeployStatus::Failed { .. }
        ));
        assert!(matches!(
            classify_post_install_probe(&healthy, Some(0)),
            HelperDeployStatus::Healthy { .. }
        ));
    }

    #[test]
    fn stale_helper_events_are_dropped_on_operation_mismatch_or_mode_switch() {
        let mut cfg = AppConfig::default();
        let mut m = Machine::ssh("box", "box.invalid");
        m.share_network = true;
        m.network_share_mode = NetworkShareMode::Auto;
        let host = m.id.clone();
        cfg.upsert_machine(m);
        let mut state = AppState::with_config(cfg);
        let source = Host::new(true);
        source.connection_revision.store(3, Ordering::Release);
        state.hosts.entries.insert(host.clone(), source.clone());

        let entry = state.net_ui.helper.entry(host.clone()).or_default();
        let op1 = entry.next_operation(3);
        let op2 = entry.next_operation(3);
        entry.status = HelperDeployStatus::Probing;

        // Stale operation_id=op1 must be ignored.
        state.handle_helper_event(
            &host,
            &source,
            HelperEvent::Probed {
                operation_id: op1,
                connection_revision: 3,
                result: Ok(RemoteHelperProbe::default()),
            },
        );
        assert_eq!(
            state.net_ui.helper[&host].status,
            HelperDeployStatus::Probing
        );

        // Stale connection_revision=2 must be ignored.
        state.handle_helper_event(
            &host,
            &source,
            HelperEvent::Probed {
                operation_id: op2,
                connection_revision: 2,
                result: Ok(RemoteHelperProbe::default()),
            },
        );
        assert_eq!(
            state.net_ui.helper[&host].status,
            HelperDeployStatus::Probing
        );

        // Switch mode to Env -> callback for op2 must be ignored!
        state
            .config
            .machines
            .iter_mut()
            .find(|m| m.id == host)
            .unwrap()
            .network_share_mode = NetworkShareMode::Env;
        state.handle_helper_event(
            &host,
            &source,
            HelperEvent::Probed {
                operation_id: op2,
                connection_revision: 3,
                result: Ok(RemoteHelperProbe::default()),
            },
        );
        assert_eq!(
            state.net_ui.helper[&host].status,
            HelperDeployStatus::Probing
        );
    }
}
