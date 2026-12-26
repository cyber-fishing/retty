//! State × Command × Blast-Radius contract tests for `src/core/` (see `docs/architecture.md`).
//!
//! Every core state machine is tested against three explicit contracts:
//! 1. **Command Matrix**: For each canonical control-plane state and each command/event variant,
//!    assert whether it is allowed, idempotent no-op, or guarded-rejected, plus its exact next state.
//! 2. **Blast-Radius Taxonomy (`L0`–`L3`)**: Every emitted `Effect` is exhaustively classified
//!    (no wildcard `_ =>` matches) so adding a new effect forces declaring its impact level and
//!    target scope at compile time.
//! 3. **Frame Conditions (Horizontal Isolation)**: Every command runs inside a multi-entity world
//!    (sibling terminals, sibling conversations, sibling hosts). Unrelated siblings are snapshotted
//!    before and after `step()` and must remain bit-for-bit identical, with zero effects targeting them.

use super::freeze::{
    DEFAULT_DRAIN_TIMEOUT_SECS, DrainSignal, FreezeCore, FreezeEffect, FreezeEvent, FreezePhase,
    FreezeScope, FreezeSessionItem, FreezeWarn, FrozenSummary,
};
use super::host_lifecycle::{HostEffect, HostEvent, HostIdentity, HostLifecycleCore};
use super::notify::{
    AlertKind, BELL_COOLDOWN_SECS, CHIME_MIN_GAP_SECS, DEFAULT_SETTLE_DELAY_SECS,
    MAX_VISIBLE_ALERTS, NotifyCore, NotifyEffect, NotifyEvent, NotifyPolicy, NotifyScope,
    SessionActivity, SessionSignalSnapshot, URGENT_SETTLE_DELAY_SECS, merge_activity,
};
use super::paste_guard::{
    PasteAck, PasteEffect, PasteEvent, PasteGuard, PasteSessionSnapshot, PasteUploadCore,
};

/// Vertical blast-radius hierarchy across the 5-node Retty architecture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BlastRadius {
    /// Pure in-memory state update or idempotent no-op (zero external effects).
    L0MemoryOnly,
    /// Local UI feedback, overlay clearing, focus hint, or frame wake timer only.
    L1LocalUi,
    /// Local single-writer disk persistence (`scratchpads/` archive load/save/upload-cancel).
    L2LocalPersistence,
    /// High-risk external side effects: writing PTY input bytes or remote host/daemon RPC/watchers.
    L3PtyOrRemote,
}

/// Horizontal target touched by an effect.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum EffectTarget {
    Terminal(usize),
    Host(String),
    GlobalUi,
}

const T1: usize = 1;
const T2: usize = 2;
const T3: usize = 3;

// ---------------------------------------------------------------------------
// 2. HostLifecycleCore: State × Command × Blast-Radius Matrix
// ---------------------------------------------------------------------------

fn host_effect_radius(effect: &HostEffect) -> BlastRadius {
    match effect {
        HostEffect::Watch { .. } | HostEffect::Detach { .. } | HostEffect::Kill { .. } => {
            BlastRadius::L3PtyOrRemote
        }
    }
}

fn host_effect_target(effect: &HostEffect) -> EffectTarget {
    match effect {
        HostEffect::Watch { generation, .. } => EffectTarget::Host(generation.host.clone()),
        HostEffect::Detach { host } | HostEffect::Kill { host, .. } => {
            EffectTarget::Host(host.clone())
        }
    }
}

#[test]
fn host_lifecycle_state_command_blast_radius_matrix() {
    use super::host_lifecycle::HostPhase;

    fn ident(sock: &str, pid: u32, proto: u32, build: &str) -> HostIdentity {
        HostIdentity {
            socket: sock.into(),
            daemon_pid: Some(pid),
            daemon_protocol: Some(proto),
            daemon_build: Some(build.into()),
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum HostStateFixture {
        Idle,
        AttachedV1,
        Detached,
    }

    let h1_id_v1 = ident("/tmp/h1.sock", 100, 15, "1.0.1+p15");
    let h1_id_v2 = ident("/tmp/h1.sock", 200, 16, "1.0.2+p16");
    let h1_id_route = ident("/tmp/h1-route2.sock", 200, 16, "1.0.2+p16");
    let h2_id = ident("/tmp/h2.sock", 900, 16, "1.0.2+p16");

    let setup = |fixture: HostStateFixture| {
        let mut core = HostLifecycleCore::new();
        // Sibling host "h2" is always active and must NEVER be touched by "h1" commands.
        let _ = core.step(HostEvent::Attach {
            host: "h2".into(),
            machine_name: "Sibling".into(),
            identity: h2_id.clone(),
        });
        match fixture {
            HostStateFixture::Idle => {}
            HostStateFixture::AttachedV1 => {
                let _ = core.step(HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v1.clone(),
                });
            }
            HostStateFixture::Detached => {
                let _ = core.step(HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v1.clone(),
                });
                let _ = core.step(HostEvent::Detach { host: "h1".into() });
            }
        }
        core
    };

    let run = |core: &mut HostLifecycleCore,
               label: &str,
               ev: HostEvent,
               max_r: BlastRadius|
     -> Vec<HostEffect> {
        let h2_gen_before = core.generation("h2").cloned();
        let h2_phase_before = core.phase("h2");
        let fx = core.step(ev);
        let observed = fx
            .iter()
            .map(host_effect_radius)
            .max()
            .unwrap_or(BlastRadius::L0MemoryOnly);
        assert!(
            observed <= max_r,
            "[{label}] blast radius {observed:?} > {max_r:?}: {fx:?}"
        );
        for e in &fx {
            assert_eq!(
                host_effect_target(e),
                EffectTarget::Host("h1".into()),
                "[{label}] effect leaked to non-target host: {e:?}"
            );
        }
        assert_eq!(
            core.generation("h2").cloned(),
            h2_gen_before,
            "[{label}] sibling host h2 generation mutated!"
        );
        assert_eq!(
            core.phase("h2"),
            h2_phase_before,
            "[{label}] sibling host h2 phase mutated!"
        );
        fx
    };

    for fixture in [
        HostStateFixture::Idle,
        HostStateFixture::AttachedV1,
        HostStateFixture::Detached,
    ] {
        // 1. Attach(same identity & name)
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation);
            let expected_r = match fixture {
                HostStateFixture::AttachedV1 => BlastRadius::L0MemoryOnly,
                HostStateFixture::Idle | HostStateFixture::Detached => BlastRadius::L3PtyOrRemote,
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Attach(same)"),
                HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v1.clone(),
                },
                expected_r,
            );
            match fixture {
                HostStateFixture::Idle => {
                    assert!(matches!(
                        fx.as_slice(),
                        [HostEffect::Watch {
                            force_restart: false,
                            reseed_notify: false,
                            ..
                        }]
                    ));
                    assert_eq!(core.phase("h1"), HostPhase::Attached);
                }
                HostStateFixture::Detached => {
                    assert!(matches!(
                        fx.as_slice(),
                        [HostEffect::Watch {
                            force_restart: false,
                            reseed_notify: true,
                            ..
                        }]
                    ));
                    assert_eq!(core.phase("h1"), HostPhase::Attached);
                }
                HostStateFixture::AttachedV1 => {
                    assert!(fx.is_empty());
                    assert_eq!(core.generation("h1").map(|g| g.generation), prev_gen);
                }
            }
        }

        // 2. Attach(new identity) -> starts/restarts watcher
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation).unwrap_or(0);
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Attach(new_identity)"),
                HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v2.clone(),
                },
                BlastRadius::L3PtyOrRemote,
            );
            let expect_force = matches!(fixture, HostStateFixture::AttachedV1);
            let expect_reseed = matches!(fixture, HostStateFixture::Detached);
            assert!(matches!(
                fx.as_slice(),
                [HostEffect::Watch {
                    force_restart,
                    reseed_notify,
                    ..
                }] if *force_restart == expect_force && *reseed_notify == expect_reseed
            ));
            assert!(core.generation("h1").unwrap().generation > prev_gen);
            assert_eq!(core.phase("h1"), HostPhase::Attached);
        }

        // 3. DaemonUpgraded(same socket path!) -> ALWAYS forces watcher restart & advances generation
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation).unwrap_or(0);
            let fx = run(
                &mut core,
                &format!("{fixture:?}::DaemonUpgraded(same_socket)"),
                HostEvent::DaemonUpgraded {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v2.clone(),
                },
                BlastRadius::L3PtyOrRemote,
            );
            assert!(matches!(
                fx.as_slice(),
                [HostEffect::Watch {
                    force_restart: true,
                    reseed_notify: false,
                    ..
                }]
            ));
            assert!(core.generation("h1").unwrap().generation > prev_gen);
            assert_eq!(core.phase("h1"), HostPhase::Attached);
        }

        // 4. RouteSwitched -> ALWAYS forces watcher restart & advances generation
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation).unwrap_or(0);
            let fx = run(
                &mut core,
                &format!("{fixture:?}::RouteSwitched"),
                HostEvent::RouteSwitched {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_route.clone(),
                },
                BlastRadius::L3PtyOrRemote,
            );
            assert!(matches!(
                fx.as_slice(),
                [HostEffect::Watch {
                    force_restart: true,
                    reseed_notify: false,
                    ..
                }]
            ));
            assert!(core.generation("h1").unwrap().generation > prev_gen);
            assert_eq!(core.phase("h1"), HostPhase::Attached);
        }

        // 5. Detach -> L0 when Idle/Detached, L3 Detach when Attached
        {
            let mut core = setup(fixture);
            let expected_r = match fixture {
                HostStateFixture::AttachedV1 => BlastRadius::L3PtyOrRemote,
                HostStateFixture::Idle | HostStateFixture::Detached => BlastRadius::L0MemoryOnly,
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Detach"),
                HostEvent::Detach { host: "h1".into() },
                expected_r,
            );
            match fixture {
                HostStateFixture::AttachedV1 => {
                    assert_eq!(fx, vec![HostEffect::Detach { host: "h1".into() }]);
                    assert_eq!(core.phase("h1"), HostPhase::Detached);
                }
                HostStateFixture::Idle => {
                    assert!(fx.is_empty());
                    assert_eq!(core.phase("h1"), HostPhase::Idle);
                }
                HostStateFixture::Detached => {
                    assert!(fx.is_empty());
                    assert_eq!(core.phase("h1"), HostPhase::Detached);
                }
            }
            assert!(core.generation("h1").is_none());
        }

        // 6. Kill -> L0 when Idle, L3 Kill(was_attached) when Attached/Detached -> always Idle
        {
            let mut core = setup(fixture);
            let expected_r = match fixture {
                HostStateFixture::Idle => BlastRadius::L0MemoryOnly,
                HostStateFixture::AttachedV1 | HostStateFixture::Detached => {
                    BlastRadius::L3PtyOrRemote
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Kill"),
                HostEvent::Kill { host: "h1".into() },
                expected_r,
            );
            match fixture {
                HostStateFixture::Idle => assert!(fx.is_empty()),
                HostStateFixture::AttachedV1 => {
                    assert_eq!(
                        fx,
                        vec![HostEffect::Kill {
                            host: "h1".into(),
                            was_attached: true,
                        }]
                    );
                }
                HostStateFixture::Detached => {
                    assert_eq!(
                        fx,
                        vec![HostEffect::Kill {
                            host: "h1".into(),
                            was_attached: false,
                        }]
                    );
                }
            }
            assert_eq!(core.phase("h1"), HostPhase::Idle);
            assert!(core.generation("h1").is_none());
        }
    }
}

// ---------------------------------------------------------------------------
// 3. PasteUploadCore: State × Command × Blast-Radius Matrix
// ---------------------------------------------------------------------------

fn paste_effect_radius(effect: &PasteEffect) -> BlastRadius {
    match effect {
        PasteEffect::Acknowledge(_) | PasteEffect::WarnCacheFailed(_) => BlastRadius::L1LocalUi,
        PasteEffect::SpawnUpload { .. }
        | PasteEffect::CancelToken { .. }
        | PasteEffect::PasteText { .. } => BlastRadius::L3PtyOrRemote,
    }
}

fn paste_effect_target(effect: &PasteEffect) -> EffectTarget {
    match effect {
        PasteEffect::Acknowledge(_) | PasteEffect::WarnCacheFailed(_) => EffectTarget::GlobalUi,
        PasteEffect::SpawnUpload { guard } => EffectTarget::Terminal(guard.terminal),
        PasteEffect::CancelToken { terminal } | PasteEffect::PasteText { terminal, .. } => {
            EffectTarget::Terminal(*terminal)
        }
    }
}

#[test]
fn paste_upload_state_command_blast_radius_matrix() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PasteStateFixture {
        Idle,
        IdleWithDeferred,
        Uploading,
        Cancelling,
        UploadingWithHover,
    }

    fn snap(terminal: usize, instance: u64, input_version: u64) -> PasteSessionSnapshot {
        PasteSessionSnapshot {
            terminal,
            alive: true,
            visible: true,
            session_instance: instance,
            input_version,
        }
    }

    let setup = |fixture: PasteStateFixture| -> (PasteUploadCore, Option<PasteGuard>) {
        let mut core = PasteUploadCore::new();
        // Sibling T2 is actively uploading; sibling T3 holds a deferred path.
        // Neither may ever be disturbed by T1 commands.
        let _ = core.step(PasteEvent::StartUpload {
            terminal: T2,
            session_instance: 20,
            input_version: 2,
            can_paste: true,
        });
        let fx3 = core.step(PasteEvent::StartUpload {
            terminal: T3,
            session_instance: 30,
            input_version: 3,
            can_paste: true,
        });
        let g3 = match fx3[0] {
            PasteEffect::SpawnUpload { guard } => guard,
            _ => panic!("expected T3 SpawnUpload"),
        };
        let _ = core.step(PasteEvent::UploadCompleted {
            guard: g3,
            result: Ok("/cache/t3.png".into()),
            current_session: Some(snap(T3, 30, 4)), // input_version moved -> Deferred
            can_paste: true,
            preedit_active: false,
        });
        assert!(core.is_uploading(T2));
        assert!(core.has_deferred(T3));

        let mut g1 = None;
        match fixture {
            PasteStateFixture::Idle => {}
            PasteStateFixture::IdleWithDeferred => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                let g = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => guard,
                    _ => panic!(),
                };
                let _ = core.step(PasteEvent::UploadCompleted {
                    guard: g,
                    result: Ok("/cache/t1.png".into()),
                    current_session: Some(snap(T1, 10, 2)),
                    can_paste: true,
                    preedit_active: false,
                });
            }
            PasteStateFixture::Uploading => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                g1 = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => Some(guard),
                    _ => None,
                };
            }
            PasteStateFixture::Cancelling => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                g1 = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => Some(guard),
                    _ => None,
                };
                let _ = core.step(PasteEvent::CancelUpload { terminal: T1 });
            }
            PasteStateFixture::UploadingWithHover => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                g1 = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => Some(guard),
                    _ => None,
                };
                let _ = core.step(PasteEvent::SetDropHover {
                    terminal: T1,
                    over: true,
                });
            }
        }
        (core, g1)
    };

    let run = |core: &mut PasteUploadCore,
               label: &str,
               ev: PasteEvent,
               max_r: BlastRadius|
     -> Vec<PasteEffect> {
        let t2_before = core.terminal_frame_snapshot(T2);
        let t3_before = core.terminal_frame_snapshot(T3);
        let fx = core.step(ev);
        let observed = fx
            .iter()
            .map(paste_effect_radius)
            .max()
            .unwrap_or(BlastRadius::L0MemoryOnly);
        assert!(
            observed <= max_r,
            "[{label}] blast radius {observed:?} > {max_r:?}: {fx:?}"
        );
        for e in &fx {
            let target = paste_effect_target(e);
            assert!(
                target == EffectTarget::GlobalUi || target == EffectTarget::Terminal(T1),
                "[{label}] effect leaked to sibling terminal: {e:?}"
            );
        }
        assert_eq!(
            core.terminal_frame_snapshot(T2),
            t2_before,
            "[{label}] sibling T2 mutated!"
        );
        assert_eq!(
            core.terminal_frame_snapshot(T3),
            t3_before,
            "[{label}] sibling T3 mutated!"
        );
        fx
    };

    for fixture in [
        PasteStateFixture::Idle,
        PasteStateFixture::IdleWithDeferred,
        PasteStateFixture::Uploading,
        PasteStateFixture::Cancelling,
        PasteStateFixture::UploadingWithHover,
    ] {
        // 1. StartUpload(can_paste=true)
        {
            let (mut core, _) = setup(fixture);
            let max_r = match fixture {
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L3PtyOrRemote
                }
                PasteStateFixture::Uploading
                | PasteStateFixture::Cancelling
                | PasteStateFixture::UploadingWithHover => BlastRadius::L1LocalUi,
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::StartUpload"),
                PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                },
                max_r,
            );
            match fixture {
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    assert!(matches!(fx.as_slice(), [PasteEffect::SpawnUpload { .. }]));
                    assert!(!core.has_deferred(T1));
                }
                _ => assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Busy)]),
            }
        }

        // 2. CancelUpload
        {
            let (mut core, _) = setup(fixture);
            let max_r = match fixture {
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    BlastRadius::L3PtyOrRemote
                }
                PasteStateFixture::Cancelling => BlastRadius::L1LocalUi,
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L0MemoryOnly
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::CancelUpload"),
                PasteEvent::CancelUpload { terminal: T1 },
                max_r,
            );
            match fixture {
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    assert!(fx.is_empty());
                }
                PasteStateFixture::Cancelling => {
                    assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Cancelling)]);
                }
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    assert_eq!(
                        fx,
                        vec![
                            PasteEffect::CancelToken { terminal: T1 },
                            PasteEffect::Acknowledge(PasteAck::Cancelling),
                        ]
                    );
                }
            }
        }

        // 3. UploadCompleted with matching guard & unchanged input -> pastes ONLY when active & not cancelling
        {
            let (mut core, g1) = setup(fixture);
            let guard = g1.unwrap_or(PasteGuard {
                terminal: T1,
                session_instance: 10,
                input_version: 1,
                job_id: 7777,
            });
            let max_r = match fixture {
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    BlastRadius::L3PtyOrRemote
                }
                PasteStateFixture::Cancelling => BlastRadius::L1LocalUi,
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L0MemoryOnly
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::UploadCompleted(ok_match)"),
                PasteEvent::UploadCompleted {
                    guard,
                    result: Ok("/cache/new.png".into()),
                    current_session: Some(snap(T1, 10, 1)),
                    can_paste: true,
                    preedit_active: false,
                },
                max_r,
            );
            match fixture {
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    assert_eq!(
                        fx,
                        vec![PasteEffect::PasteText {
                            terminal: T1,
                            text: "/cache/new.png".into(),
                        }]
                    );
                }
                PasteStateFixture::Cancelling => {
                    assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Cancelled)]);
                }
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    assert!(fx.is_empty());
                }
            }
        }

        // 4. UploadCompleted with instance mismatch (terminal replaced) -> NEVER reaches L3 PTY paste
        {
            let (mut core, g1) = setup(fixture);
            let guard = g1.unwrap_or(PasteGuard {
                terminal: T1,
                session_instance: 10,
                input_version: 1,
                job_id: 7777,
            });
            let fx = run(
                &mut core,
                &format!("{fixture:?}::UploadCompleted(instance_mismatch)"),
                PasteEvent::UploadCompleted {
                    guard,
                    result: Ok("/cache/stale.png".into()),
                    current_session: Some(snap(T1, 999, 1)),
                    can_paste: true,
                    preedit_active: false,
                },
                BlastRadius::L1LocalUi,
            );
            assert!(
                !fx.iter()
                    .any(|e| matches!(e, PasteEffect::PasteText { .. }))
            );
            assert!(
                !core.is_uploading(T1),
                "{fixture:?}: stale completion should leave T1 non-uploading"
            );
        }

        // 5. TakeDeferred(can_paste=true, preedit=false) vs preedit=true
        {
            let (mut core, _) = setup(fixture);
            let fx_preedit = run(
                &mut core,
                &format!("{fixture:?}::TakeDeferred(preedit)"),
                PasteEvent::TakeDeferred {
                    terminal: T1,
                    can_paste: true,
                    preedit_active: true,
                },
                BlastRadius::L0MemoryOnly,
            );
            assert!(fx_preedit.is_empty());

            let max_r = if fixture == PasteStateFixture::IdleWithDeferred {
                BlastRadius::L3PtyOrRemote
            } else {
                BlastRadius::L0MemoryOnly
            };
            let fx_take = run(
                &mut core,
                &format!("{fixture:?}::TakeDeferred(ready)"),
                PasteEvent::TakeDeferred {
                    terminal: T1,
                    can_paste: true,
                    preedit_active: false,
                },
                max_r,
            );
            if fixture == PasteStateFixture::IdleWithDeferred {
                assert_eq!(
                    fx_take,
                    vec![PasteEffect::PasteText {
                        terminal: T1,
                        text: "/cache/t1.png".into(),
                    }]
                );
                assert!(!core.has_deferred(T1));
            } else {
                assert!(fx_take.is_empty());
            }
        }

        // 6. TerminalReset(T1) cancels active upload, clears deferred & hover, zero sibling impact
        {
            let (mut core, _) = setup(fixture);
            let max_r = match fixture {
                PasteStateFixture::Uploading
                | PasteStateFixture::Cancelling
                | PasteStateFixture::UploadingWithHover => BlastRadius::L3PtyOrRemote,
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L0MemoryOnly
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::TerminalReset"),
                PasteEvent::TerminalReset { terminal: T1 },
                max_r,
            );
            assert!(!core.is_uploading(T1));
            assert!(!core.has_deferred(T1));
            assert!(core.active_guard(T1).is_none());
            if matches!(
                fixture,
                PasteStateFixture::Uploading
                    | PasteStateFixture::Cancelling
                    | PasteStateFixture::UploadingWithHover
            ) {
                assert_eq!(fx, vec![PasteEffect::CancelToken { terminal: T1 }]);
            } else {
                assert!(fx.is_empty());
            }
        }
    }
}

/// Exhaustive blast-radius classification for `NotifyCore` effects.
/// `NotifyCore` is strictly bounded to `L1LocalUi` (never disk, never PTY, never network).
fn notify_effect_radius(effect: &NotifyEffect) -> BlastRadius {
    match effect {
        NotifyEffect::SyncHud(_)
        | NotifyEffect::PlayChime(_)
        | NotifyEffect::FocusSession { .. }
        | NotifyEffect::WakeAfter(_) => BlastRadius::L1LocalUi,
    }
}

fn max_notify_radius(effects: &[NotifyEffect]) -> BlastRadius {
    effects
        .iter()
        .map(notify_effect_radius)
        .max()
        .unwrap_or(BlastRadius::L0MemoryOnly)
}

#[test]
fn notify_core_state_command_blast_radius_and_sibling_isolation_matrix() {
    const T1: usize = 1;
    const T2: usize = 2; // Untouched sibling session

    let snap = |sid: usize, activity: SessionActivity, bell: u64| SessionSignalSnapshot {
        session_id: sid,
        page_id: format!("page-{sid}"),
        machine_name: format!("Host-{sid}"),
        tab_title: format!("tab-{sid}"),
        agent_name: Some("Antigravity".into()),
        activity,
        bell_count: bell,
    };

    // 1. merge_activity priority: Blocked > Error > Working > Done > Idle.
    assert_eq!(
        merge_activity(
            Some(SessionActivity::Blocked),
            Some(SessionActivity::Working)
        ),
        SessionActivity::Blocked
    );
    assert_eq!(
        merge_activity(
            Some(SessionActivity::Working),
            Some(SessionActivity::Blocked)
        ),
        SessionActivity::Blocked
    );
    assert_eq!(
        merge_activity(Some(SessionActivity::Error), Some(SessionActivity::Done)),
        SessionActivity::Error
    );
    assert_eq!(
        merge_activity(Some(SessionActivity::Idle), Some(SessionActivity::Done)),
        SessionActivity::Done
    );

    // 2. Startup baseline seeding MUST be L0 no-op (never spams on attach/restore).
    let mut core = NotifyCore::new(NotifyPolicy::default());
    let fx_seed_t1 = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 5)),
        10.0,
    );
    let fx_seed_t2 = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 2)),
        10.0,
    );
    assert_eq!(max_notify_radius(&fx_seed_t1), BlastRadius::L0MemoryOnly);
    assert_eq!(max_notify_radius(&fx_seed_t2), BlastRadius::L0MemoryOnly);
    assert!(core.active_alerts().is_empty());

    // Focus T2 in foreground so T1 is backgrounded (unfocused).
    let fx_focus = core.step(
        NotifyEvent::FocusChanged {
            window_focused: true,
            focused_session: Some(T2),
        },
        10.1,
    );
    assert_eq!(max_notify_radius(&fx_focus), BlastRadius::L0MemoryOnly);

    // Snapshot T2's tracking state before running T1's entire transition lifecycle.
    let sib_before = core.tracked_session(T2);

    // 3. Focused session (T2) transitions Working -> Blocked while window focused: suppressed (L0).
    let fx_suppressed = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Blocked, 2)),
        11.0,
    );
    assert_eq!(max_notify_radius(&fx_suppressed), BlastRadius::L0MemoryOnly);
    assert!(core.active_alerts().is_empty());
    // Restore T2 to Working for subsequent sibling checks.
    core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 2)),
        11.1,
    );
    assert_eq!(core.tracked_session(T2), sib_before);

    // 4. Unfocused T1 transitions Working -> Blocked AND rings BEL in same frame:
    //    enters Pending (1s anti-jitter), deduplicates simultaneous BEL, then fires
    //    exactly ONE Blocked card + ONE Blocked chime at fire_at.
    core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Working, 5)),
        12.0,
    );
    let fx_blk_pending = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 6)),
        13.0,
    );
    assert_eq!(max_notify_radius(&fx_blk_pending), BlastRadius::L1LocalUi);
    assert!(core.active_alerts().is_empty());
    assert_eq!(core.pending_alert(T1), Some(AlertKind::Blocked));
    assert!(
        !fx_blk_pending
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    // Early tick strictly before URGENT_SETTLE_DELAY_SECS (1.0s) keeps alert pending.
    let fx_blk_early = core.step(NotifyEvent::Tick, 13.5);
    assert!(core.active_alerts().is_empty());
    assert!(
        !fx_blk_early
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    // Tick at fire_at emits Blocked card + chime.
    let fx_blocked = core.step(NotifyEvent::Tick, 13.0 + URGENT_SETTLE_DELAY_SECS);
    assert_eq!(max_notify_radius(&fx_blocked), BlastRadius::L1LocalUi);
    assert!(fx_blocked.contains(&NotifyEffect::PlayChime(AlertKind::Blocked)));
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].kind, AlertKind::Blocked);
    assert_eq!(core.active_alerts()[0].session_id, T1);
    assert_eq!(core.tracked_session(T2), sib_before);

    // 5. Trailing BEL within BELL_COOLDOWN_SECS (e.g. `agy` notifications + OSC 9;4;4) is L0 no-op.
    let fx_dedup_bell = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 7)),
        13.0 + URGENT_SETTLE_DELAY_SECS + BELL_COOLDOWN_SECS - 0.5,
    );
    assert_eq!(max_notify_radius(&fx_dedup_bell), BlastRadius::L0MemoryOnly);
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].kind, AlertKind::Blocked);

    // 6. Repeated Blocked -> Blocked is L0 no-op.
    let fx_repeat = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 7)),
        16.0,
    );
    assert_eq!(max_notify_radius(&fx_repeat), BlastRadius::L0MemoryOnly);

    // 7. Activating the HUD card dismisses it and emits FocusSession(T1).
    let alert_id = core.active_alerts()[0].id;
    let fx_act = core.step(NotifyEvent::Activate(alert_id), 16.5);
    assert_eq!(max_notify_radius(&fx_act), BlastRadius::L1LocalUi);
    assert!(fx_act.contains(&NotifyEffect::FocusSession {
        session_id: T1,
        page_id: "page-1".into(),
    }));
    assert!(core.active_alerts().is_empty());
    // Stale activation of an already dismissed card is L0 no-op.
    assert!(core.step(NotifyEvent::Activate(alert_id), 16.6).is_empty());

    // 8. Window loses focus -> Done enters 5s settle delay (Herdr quiet confirm):
    //    - Early tick at +4.9s emits WakeAfter only (zero HUD, zero chime).
    //    - Resuming Working cancels silently (zero alert even at +10s).
    //    - Once quiet for full 5s, Done fires HUD + chime, and second BEL in same idle cycle is L0!
    core.step(
        NotifyEvent::FocusChanged {
            window_focused: false,
            focused_session: Some(T2),
        },
        17.0,
    );
    let fx_done_pend = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 2)),
        18.0,
    );
    assert!(core.active_alerts().is_empty());
    assert_eq!(core.pending_alert(T2), Some(AlertKind::Done));
    assert!(
        !fx_done_pend
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    let fx_done_early = core.step(
        NotifyEvent::Tick,
        18.0 + DEFAULT_SETTLE_DELAY_SECS as f64 - 0.1,
    );
    assert!(core.active_alerts().is_empty());
    assert!(
        !fx_done_early
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    // Mid-task resume cancels pending Done silently (L0).
    let fx_quiet_cancel = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 2)),
        23.0,
    );
    assert_eq!(
        max_notify_radius(&fx_quiet_cancel),
        BlastRadius::L0MemoryOnly
    );
    assert_eq!(core.pending_alert(T2), None);
    let fx_after_cancel = core.step(NotifyEvent::Tick, 30.0);
    assert!(core.active_alerts().is_empty());
    assert_eq!(
        max_notify_radius(&fx_after_cancel),
        BlastRadius::L0MemoryOnly
    );

    // Stay quiet for full 5s -> Done fires; regaining focus dismisses it cleanly.
    core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 2)),
        31.0,
    );
    let fx_done = core.step(NotifyEvent::Tick, 31.0 + DEFAULT_SETTLE_DELAY_SECS as f64);
    assert!(fx_done.contains(&NotifyEffect::PlayChime(AlertKind::Done)));
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].kind, AlertKind::Done);

    // Second BEL in same unfocused idle cycle (after cooldown) is STILL suppressed (once per cycle).
    let fx_idle_bell = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 3)),
        40.0,
    );
    assert_eq!(max_notify_radius(&fx_idle_bell), BlastRadius::L0MemoryOnly);

    let fx_regain = core.step(
        NotifyEvent::FocusChanged {
            window_focused: true,
            focused_session: Some(T2),
        },
        41.0,
    );
    assert!(fx_regain.contains(&NotifyEffect::SyncHud(Vec::new())));
    assert!(core.active_alerts().is_empty());

    // 8b. NotifyScope::ImportantOnly suppresses Done/Bell while keeping Blocked/Error.
    core.step(
        NotifyEvent::PolicyUpdated(NotifyPolicy {
            hud_enabled: true,
            sound_enabled: true,
            only_when_unfocused: true,
            settle_delay_secs: 0,
            scope: NotifyScope::ImportantOnly,
        }),
        42.0,
    );
    core.step(
        NotifyEvent::FocusChanged {
            window_focused: false,
            focused_session: None,
        },
        42.0,
    );
    core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 3)),
        42.0,
    );
    let fx_done_filtered = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 3)),
        42.5,
    );
    assert_eq!(
        max_notify_radius(&fx_done_filtered),
        BlastRadius::L0MemoryOnly
    );
    let fx_bell_filtered = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 4)),
        43.0,
    );
    assert_eq!(
        max_notify_radius(&fx_bell_filtered),
        BlastRadius::L0MemoryOnly
    );
    let fx_err_kept = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Error, 4)),
        43.5,
    );
    assert!(fx_err_kept.contains(&NotifyEffect::PlayChime(AlertKind::Error)));
    core.step(NotifyEvent::Dismiss(core.active_alerts()[0].id), 43.6);

    // 9. With settle_delay_secs = 0 (immediate mode), test stack cap (MAX_VISIBLE_ALERTS = 3),
    //    Blocked eviction priority, global chime rate limit, and Tick TTL expiry.
    core.step(
        NotifyEvent::PolicyUpdated(NotifyPolicy {
            hud_enabled: true,
            sound_enabled: true,
            only_when_unfocused: true,
            settle_delay_secs: 0,
            scope: NotifyScope::All,
        }),
        44.0,
    );
    for sid in [10, 11, 12, 13] {
        core.step(
            NotifyEvent::SessionObserved(snap(sid, SessionActivity::Working, 0)),
            44.0,
        );
    }
    let fx_b = core.step(
        NotifyEvent::SessionObserved(snap(10, SessionActivity::Blocked, 0)),
        45.0,
    );
    assert!(fx_b.contains(&NotifyEffect::PlayChime(AlertKind::Blocked)));
    // Second alert inside CHIME_MIN_GAP_SECS shows HUD card but suppresses overlapping chime.
    let fx_d1 = core.step(
        NotifyEvent::SessionObserved(snap(11, SessionActivity::Done, 0)),
        45.0 + CHIME_MIN_GAP_SECS * 0.5,
    );
    assert!(
        !fx_d1
            .iter()
            .any(|e| matches!(e, NotifyEffect::PlayChime(_)))
    );
    core.step(
        NotifyEvent::SessionObserved(snap(12, SessionActivity::Done, 0)),
        46.0,
    );
    core.step(
        NotifyEvent::SessionObserved(snap(13, SessionActivity::Done, 0)),
        47.0,
    );
    assert_eq!(core.active_alerts().len(), MAX_VISIBLE_ALERTS);
    assert!(
        core.active_alerts()
            .iter()
            .any(|a| a.session_id == 10 && a.kind == AlertKind::Blocked),
        "Blocked card must survive eviction ahead of older Done cards"
    );

    // Verify early Tick strictly before Done TTL (6s) keeps all cards intact.
    let fx_tick_early = core.step(NotifyEvent::Tick, 50.5);
    assert!(
        !fx_tick_early
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_))),
        "Tick before Done TTL (45.0 + 6.0 = 51.0) must not expire cards early"
    );
    assert_eq!(core.active_alerts().len(), MAX_VISIBLE_ALERTS);

    // Tick past Done TTL (6s) expires Done cards while Blocked card (15s TTL) remains.
    let fx_tick_mid = core.step(NotifyEvent::Tick, 54.0);
    assert!(
        fx_tick_mid
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_)))
    );
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].session_id, 10);

    // Resuming session 10 to Working auto-dismisses its Blocked card immediately.
    let fx_resume = core.step(
        NotifyEvent::SessionObserved(snap(10, SessionActivity::Working, 0)),
        55.0,
    );
    assert!(fx_resume.contains(&NotifyEffect::SyncHud(Vec::new())));
    assert!(core.active_alerts().is_empty());

    // 10. Policy disabling HUD immediately clears active cards; disabling sound suppresses chimes.
    core.step(
        NotifyEvent::SessionObserved(snap(10, SessionActivity::Blocked, 0)),
        56.0,
    );
    assert_eq!(core.active_alerts().len(), 1);
    let fx_off = core.step(
        NotifyEvent::PolicyUpdated(NotifyPolicy {
            hud_enabled: false,
            sound_enabled: false,
            only_when_unfocused: true,
            settle_delay_secs: DEFAULT_SETTLE_DELAY_SECS,
            scope: NotifyScope::All,
        }),
        56.5,
    );
    assert!(!core.policy().hud_enabled);
    assert!(fx_off.contains(&NotifyEffect::SyncHud(Vec::new())));
    assert!(core.active_alerts().is_empty());
    let fx_muted = core.step(
        NotifyEvent::SessionObserved(snap(11, SessionActivity::Blocked, 0)),
        58.0,
    );
    assert_eq!(max_notify_radius(&fx_muted), BlastRadius::L0MemoryOnly);
}

fn freeze_effect_radius(effect: &FreezeEffect) -> BlastRadius {
    match effect {
        FreezeEffect::WakeAfter(_) | FreezeEffect::DrainTimedOut { .. } | FreezeEffect::Warn(_) => {
            BlastRadius::L1LocalUi
        }
        FreezeEffect::CommitSnapshot { .. } | FreezeEffect::ArchiveConsumedSnapshot { .. } => {
            BlastRadius::L2LocalPersistence
        }
        FreezeEffect::SendGracefulStop { .. } | FreezeEffect::ExecuteThaw { .. } => {
            BlastRadius::L3PtyOrRemote
        }
    }
}

fn max_freeze_radius(effects: &[FreezeEffect]) -> BlastRadius {
    effects
        .iter()
        .map(freeze_effect_radius)
        .max()
        .unwrap_or(BlastRadius::L0MemoryOnly)
}

#[test]
fn freeze_core_state_command_blast_radius_matrix() {
    let sample_items = || {
        vec![
            FreezeSessionItem {
                terminal_id: 1,
                host: "local".into(),
                is_agent: true,
                agent_name: Some("Demo".into()),
                agent_busy: true,
                has_resume_cmd: true,
                env_var_count: 2,
                redacted_env_count: 1,
                alive: true,
            },
            FreezeSessionItem {
                terminal_id: 2,
                host: "local".into(),
                is_agent: false,
                agent_name: None,
                agent_busy: false,
                has_resume_cmd: false,
                env_var_count: 0,
                redacted_env_count: 0,
                alive: true,
            },
        ]
    };
    let sample_summary = |id: u64| FrozenSummary {
        freeze_id: id,
        scope: FreezeScope::Workspace,
        created_at_secs: 1_700_000_000,
        agent_count: 1,
        plain_count: 1,
    };

    // Blocked state MUST NEVER emit L2 persistence or L3 PTY/remote effects.
    let mut blocked = FreezeCore::new();
    let fx = blocked.step(FreezeEvent::LoadSnapshot(Err("corrupt".into())), 1.0);
    assert_eq!(blocked.phase(), FreezePhase::Blocked);
    assert_eq!(max_freeze_radius(&fx), BlastRadius::L1LocalUi);
    for ev in [
        FreezeEvent::BeginFreeze {
            scope: FreezeScope::Workspace,
            items: sample_items(),
        },
        FreezeEvent::ConfirmFreeze {
            drain_timeout_secs: DEFAULT_DRAIN_TIMEOUT_SECS,
        },
        FreezeEvent::CommitNow { freeze_id: 1 },
        FreezeEvent::Thaw,
        FreezeEvent::DismissSnapshot,
        FreezeEvent::EmergencyCommitted(sample_summary(1)),
    ] {
        let out = blocked.step(ev, 2.0);
        assert!(
            max_freeze_radius(&out) <= BlastRadius::L1LocalUi,
            "Blocked FreezeCore emitted >L1 effect: {out:?}"
        );
        assert_eq!(blocked.phase(), FreezePhase::Blocked);
    }

    // Stale freeze_id callbacks in Draining MUST stay L0.
    let mut core = FreezeCore::new();
    core.step(
        FreezeEvent::BeginFreeze {
            scope: FreezeScope::Workspace,
            items: sample_items(),
        },
        10.0,
    );
    let drain_fx = core.step(
        FreezeEvent::ConfirmFreeze {
            drain_timeout_secs: 5.0,
        },
        11.0,
    );
    assert_eq!(max_freeze_radius(&drain_fx), BlastRadius::L3PtyOrRemote);
    assert!(drain_fx.contains(&FreezeEffect::SendGracefulStop {
        freeze_id: 1,
        terminal_id: 1,
        signal: DrainSignal::SigTerm,
    }));
    assert!(drain_fx.contains(&FreezeEffect::SendGracefulStop {
        freeze_id: 1,
        terminal_id: 2,
        signal: DrainSignal::SigHup,
    }));
    let stale_exit = core.step(
        FreezeEvent::SessionExited {
            freeze_id: 99,
            terminal_id: 1,
        },
        12.0,
    );
    assert_eq!(max_freeze_radius(&stale_exit), BlastRadius::L0MemoryOnly);
    let stale_commit = core.step(FreezeEvent::CommitNow { freeze_id: 99 }, 12.5);
    assert_eq!(max_freeze_radius(&stale_commit), BlastRadius::L0MemoryOnly);

    // Timeout surfaces DrainTimedOut (L1), never SIGKILL (L3).
    let timeout_fx = core.step(FreezeEvent::Tick, 16.0);
    assert_eq!(max_freeze_radius(&timeout_fx), BlastRadius::L1LocalUi);
    assert!(matches!(
        timeout_fx.as_slice(),
        [FreezeEffect::DrainTimedOut { freeze_id: 1, .. }]
    ));

    // Explicit CommitNow + Ok moves to Frozen; BeginFreeze warns L1 without clobbering; Thaw emits L3+L2.
    let commit_fx = core.step(FreezeEvent::CommitNow { freeze_id: 1 }, 17.0);
    assert_eq!(
        max_freeze_radius(&commit_fx),
        BlastRadius::L2LocalPersistence
    );
    core.step(
        FreezeEvent::CommitResult {
            freeze_id: 1,
            result: Ok(sample_summary(1)),
        },
        17.5,
    );
    assert_eq!(core.phase(), FreezePhase::Frozen);
    let blocked_re_freeze = core.step(
        FreezeEvent::BeginFreeze {
            scope: FreezeScope::Workspace,
            items: sample_items(),
        },
        18.0,
    );
    assert_eq!(
        blocked_re_freeze,
        vec![FreezeEffect::Warn(FreezeWarn::UnconsumedSnapshot)]
    );
    let thaw_fx = core.step(FreezeEvent::Thaw, 19.0);
    assert_eq!(max_freeze_radius(&thaw_fx), BlastRadius::L3PtyOrRemote);
    assert_eq!(core.phase(), FreezePhase::Idle);
}
