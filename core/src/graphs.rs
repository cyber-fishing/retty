//! Declarative macroscopic program graphs (`GraphSpec`) for Retty's high-risk cores.
//!
//! Single source of truth consumed by:
//! 1. `core/src/contracts.rs` (Tarjan `SCC == 1`, Store write permissions, coverage-guided walkers).
//! 2. `src/tests/topology_contracts.rs` (zero-drift Mermaid verification against `docs/architecture.md`).

use crate::harness::{EdgeSpec, GraphSpec, NodeSpec, StoreKind};

// ---------------------------------------------------------------------------
// 1. AgentPadCore: Attachment Graph
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AttachmentNode {
    Unbound,
    PtyOnly,
    Conversation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AttachmentEdge {
    SyncPtyOnly,
    SyncConversation,
    UpgradeConversation,
    SwitchOrRebind,
    RevokeOrClose,
}

pub const ALL_ATTACHMENT_EDGES: [AttachmentEdge; 5] = [
    AttachmentEdge::SyncPtyOnly,
    AttachmentEdge::SyncConversation,
    AttachmentEdge::UpgradeConversation,
    AttachmentEdge::SwitchOrRebind,
    AttachmentEdge::RevokeOrClose,
];

pub fn agent_pad_attachment_graph() -> GraphSpec<AttachmentNode, AttachmentEdge> {
    GraphSpec {
        name: "AgentPadAttachment",
        nodes: vec![
            NodeSpec {
                node: AttachmentNode::Unbound,
                label: "Unbound",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::DeskScratchpadArchive],
            },
            NodeSpec {
                node: AttachmentNode::PtyOnly,
                label: "PtyOnly",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::DeskScratchpadArchive],
            },
            NodeSpec {
                node: AttachmentNode::Conversation,
                label: "Conversation",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::DeskInbox],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: AttachmentNode::Unbound,
                edge: AttachmentEdge::SyncPtyOnly,
                label: "Sync(session_id, healthy)",
                to: AttachmentNode::PtyOnly,
                is_fault: false,
            },
            EdgeSpec {
                from: AttachmentNode::Unbound,
                edge: AttachmentEdge::SyncConversation,
                label: "Sync(session_id + conv + binding_id)",
                to: AttachmentNode::Conversation,
                is_fault: false,
            },
            EdgeSpec {
                from: AttachmentNode::PtyOnly,
                edge: AttachmentEdge::UpgradeConversation,
                label: "Sync(upgrade -> LoadPad + FetchHistory)",
                to: AttachmentNode::Conversation,
                is_fault: false,
            },
            EdgeSpec {
                from: AttachmentNode::PtyOnly,
                edge: AttachmentEdge::RevokeOrClose,
                label: "Revoke / Unhealthy / TerminalClosed",
                to: AttachmentNode::Unbound,
                is_fault: true,
            },
            EdgeSpec {
                from: AttachmentNode::Conversation,
                edge: AttachmentEdge::SwitchOrRebind,
                label: "Sync(switch conv or binding_id -> Save + Load + Fetch)",
                to: AttachmentNode::Conversation,
                is_fault: false,
            },
            EdgeSpec {
                from: AttachmentNode::Conversation,
                edge: AttachmentEdge::RevokeOrClose,
                label: "Revoke / Takeover / Unhealthy / TerminalClosed",
                to: AttachmentNode::Unbound,
                is_fault: true,
            },
        ],
    }
}

// ---------------------------------------------------------------------------
// 2. AgentPadCore: Delivery & Archive Durability Graph
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeliveryNode {
    Unbound,
    LocalDraft,
    Idle,
    BlockedArchive,
    StagingRemote,
    AwaitingEnter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeliveryEdge {
    OpenLocalDraft,
    DeliverLocalDraft,
    CloseLocalDraft,
    UpgradeToConversation,
    BindAndOpen,
    LoadCorruptArchive,
    SwitchHealthyConv,
    DeliverLocalAuto,
    DeliverRemoteAuto,
    DraftStagedOk,
    DraftStagedErr,
    TickBeforeSubmitDelay,
    TickAtSubmitDelay,
    ManualInputMoved,
    RevokeOrClose,
}

pub const ALL_DELIVERY_EDGES: [DeliveryEdge; 15] = [
    DeliveryEdge::OpenLocalDraft,
    DeliveryEdge::DeliverLocalDraft,
    DeliveryEdge::CloseLocalDraft,
    DeliveryEdge::UpgradeToConversation,
    DeliveryEdge::BindAndOpen,
    DeliveryEdge::LoadCorruptArchive,
    DeliveryEdge::SwitchHealthyConv,
    DeliveryEdge::DeliverLocalAuto,
    DeliveryEdge::DeliverRemoteAuto,
    DeliveryEdge::DraftStagedOk,
    DeliveryEdge::DraftStagedErr,
    DeliveryEdge::TickBeforeSubmitDelay,
    DeliveryEdge::TickAtSubmitDelay,
    DeliveryEdge::ManualInputMoved,
    DeliveryEdge::RevokeOrClose,
];

pub fn agent_pad_delivery_graph() -> GraphSpec<DeliveryNode, DeliveryEdge> {
    GraphSpec {
        name: "AgentPadDelivery",
        nodes: vec![
            NodeSpec {
                node: DeliveryNode::Unbound,
                label: "Unbound",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
            },
            NodeSpec {
                node: DeliveryNode::LocalDraft,
                label: "LocalDraft",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskScratchpadArchive, StoreKind::DeskConfig],
            },
            NodeSpec {
                node: DeliveryNode::Idle,
                label: "Idle",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::DeskInbox],
            },
            NodeSpec {
                node: DeliveryNode::BlockedArchive,
                label: "BlockedArchive",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskScratchpadArchive, StoreKind::DeskConfig],
            },
            NodeSpec {
                node: DeliveryNode::StagingRemote,
                label: "StagingRemote",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::DeskInbox],
            },
            NodeSpec {
                node: DeliveryNode::AwaitingEnter,
                label: "AwaitingEnter",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                ],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::DeskInbox],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: DeliveryNode::Unbound,
                edge: DeliveryEdge::OpenLocalDraft,
                label: "OpenPad (unbound live terminal, zero disk archive)",
                to: DeliveryNode::LocalDraft,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::LocalDraft,
                edge: DeliveryEdge::DeliverLocalDraft,
                label: "DeliverDraft(unbound) -> Paste + Enter (zero archive)",
                to: DeliveryNode::LocalDraft,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::LocalDraft,
                edge: DeliveryEdge::UpgradeToConversation,
                label: "Sync(conv) -> keep open + AdoptLocalPad + LoadPad",
                to: DeliveryNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::LocalDraft,
                edge: DeliveryEdge::CloseLocalDraft,
                label: "ClosePad / TerminalClosed",
                to: DeliveryNode::Unbound,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::Unbound,
                edge: DeliveryEdge::BindAndOpen,
                label: "Sync + PadLoaded(Ok) + OpenPad / AutoOpen",
                to: DeliveryNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::Idle,
                edge: DeliveryEdge::LoadCorruptArchive,
                label: "PadLoaded(Failed) -> Blocked",
                to: DeliveryNode::BlockedArchive,
                is_fault: true,
            },
            EdgeSpec {
                from: DeliveryNode::Idle,
                edge: DeliveryEdge::DeliverLocalAuto,
                label: "DeliverDraft(local, auto_submit) -> PasteCommitted",
                to: DeliveryNode::AwaitingEnter,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::Idle,
                edge: DeliveryEdge::DeliverRemoteAuto,
                label: "DeliverDraft(remote) -> StageRemoteDraft",
                to: DeliveryNode::StagingRemote,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::Idle,
                edge: DeliveryEdge::RevokeOrClose,
                label: "Revoke / TerminalClosed",
                to: DeliveryNode::Unbound,
                is_fault: true,
            },
            EdgeSpec {
                from: DeliveryNode::BlockedArchive,
                edge: DeliveryEdge::SwitchHealthyConv,
                label: "Sync(healthy conv) -> zero SavePad on blocked",
                to: DeliveryNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::BlockedArchive,
                edge: DeliveryEdge::RevokeOrClose,
                label: "Revoke / TerminalClosed -> zero SavePad",
                to: DeliveryNode::Unbound,
                is_fault: true,
            },
            EdgeSpec {
                from: DeliveryNode::StagingRemote,
                edge: DeliveryEdge::DraftStagedOk,
                label: "DraftStaged(Ok, guard match) -> PasteCommitted",
                to: DeliveryNode::AwaitingEnter,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::StagingRemote,
                edge: DeliveryEdge::DraftStagedErr,
                label: "DraftStaged(Err) -> Warn",
                to: DeliveryNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: DeliveryNode::StagingRemote,
                edge: DeliveryEdge::ManualInputMoved,
                label: "DraftStaged(stale TargetGuard) -> Warn",
                to: DeliveryNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: DeliveryNode::StagingRemote,
                edge: DeliveryEdge::RevokeOrClose,
                label: "Revoke / TerminalClosed -> Cancel",
                to: DeliveryNode::Unbound,
                is_fault: true,
            },
            EdgeSpec {
                from: DeliveryNode::AwaitingEnter,
                edge: DeliveryEdge::TickBeforeSubmitDelay,
                label: "Tick(clock < fire_at) -> WakeAfter only",
                to: DeliveryNode::AwaitingEnter,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::AwaitingEnter,
                edge: DeliveryEdge::TickAtSubmitDelay,
                label: "Tick(clock >= fire_at, guard match) -> SendEnter",
                to: DeliveryNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: DeliveryNode::AwaitingEnter,
                edge: DeliveryEdge::ManualInputMoved,
                label: "Tick(input_version changed) -> silent abort",
                to: DeliveryNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: DeliveryNode::AwaitingEnter,
                edge: DeliveryEdge::RevokeOrClose,
                label: "Revoke / TerminalClosed -> abort Enter",
                to: DeliveryNode::Unbound,
                is_fault: true,
            },
        ],
    }
}

// ---------------------------------------------------------------------------
// 3. HostLifecycleCore Graph
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostNode {
    Idle,
    Attached,
    Detached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostEdge {
    Attach,
    AttachSameIdempotent,
    AttachNewIdentity,
    DaemonUpgradedSameSocket,
    RouteSwitched,
    Detach,
    Kill,
}

pub const ALL_HOST_EDGES: [HostEdge; 7] = [
    HostEdge::Attach,
    HostEdge::AttachSameIdempotent,
    HostEdge::AttachNewIdentity,
    HostEdge::DaemonUpgradedSameSocket,
    HostEdge::RouteSwitched,
    HostEdge::Detach,
    HostEdge::Kill,
];

pub fn host_lifecycle_graph() -> GraphSpec<HostNode, HostEdge> {
    GraphSpec {
        name: "HostLifecycle",
        nodes: vec![
            NodeSpec {
                node: HostNode::Idle,
                label: "Idle",
                allowed_writes: &[StoreKind::RemoteNetwork],
                forbidden_writes: &[
                    StoreKind::DeskConfig,
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                ],
            },
            NodeSpec {
                node: HostNode::Attached,
                label: "Attached",
                allowed_writes: &[StoreKind::RemoteNetwork],
                forbidden_writes: &[
                    StoreKind::DeskConfig,
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                ],
            },
            NodeSpec {
                node: HostNode::Detached,
                label: "Detached",
                allowed_writes: &[StoreKind::RemoteNetwork],
                forbidden_writes: &[
                    StoreKind::DeskConfig,
                    StoreKind::DeskScratchpadArchive,
                    StoreKind::PtyBytes,
                ],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: HostNode::Idle,
                edge: HostEdge::Attach,
                label: "Attach -> Watch(gen+1, force=false, reseed=false)",
                to: HostNode::Attached,
                is_fault: false,
            },
            EdgeSpec {
                from: HostNode::Attached,
                edge: HostEdge::AttachSameIdempotent,
                label: "Attach(same identity) -> L0 no-op",
                to: HostNode::Attached,
                is_fault: false,
            },
            EdgeSpec {
                from: HostNode::Attached,
                edge: HostEdge::AttachNewIdentity,
                label: "Attach(new identity) -> Watch(gen+1, force=true)",
                to: HostNode::Attached,
                is_fault: false,
            },
            EdgeSpec {
                from: HostNode::Attached,
                edge: HostEdge::DaemonUpgradedSameSocket,
                label: "DaemonUpgraded(same socket) -> Watch(gen+1, force=true)",
                to: HostNode::Attached,
                is_fault: true,
            },
            EdgeSpec {
                from: HostNode::Attached,
                edge: HostEdge::RouteSwitched,
                label: "RouteSwitched -> Watch(gen+1, force=true)",
                to: HostNode::Attached,
                is_fault: true,
            },
            EdgeSpec {
                from: HostNode::Attached,
                edge: HostEdge::Detach,
                label: "Detach -> stop watchers + silence alerts (remote tasks keep running)",
                to: HostNode::Detached,
                is_fault: false,
            },
            EdgeSpec {
                from: HostNode::Detached,
                edge: HostEdge::Attach,
                label: "Attach -> Watch(gen+1, force=false, reseed=true)",
                to: HostNode::Attached,
                is_fault: false,
            },
            EdgeSpec {
                from: HostNode::Attached,
                edge: HostEdge::Kill,
                label: "Kill -> close remote tasks + remove tabs + purge alerts",
                to: HostNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: HostNode::Detached,
                edge: HostEdge::Kill,
                label: "Kill -> clear dormant tasks/tabs + purge alerts",
                to: HostNode::Idle,
                is_fault: true,
            },
        ],
    }
}

// ---------------------------------------------------------------------------
// 4. PasteUploadCore Graph
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PasteNode {
    Idle,
    Deferred,
    Uploading,
    Cancelling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PasteEdge {
    StartUpload,
    UploadOkMatch,
    UploadOkInputMoved,
    UploadFailed,
    SpawnFailed,
    StaleInstanceMismatch,
    CancelUpload,
    UploadFinishedWhileCancelling,
    TakeDeferredReady,
    TerminalReset,
}

pub const ALL_PASTE_EDGES: [PasteEdge; 10] = [
    PasteEdge::StartUpload,
    PasteEdge::UploadOkMatch,
    PasteEdge::UploadOkInputMoved,
    PasteEdge::UploadFailed,
    PasteEdge::SpawnFailed,
    PasteEdge::StaleInstanceMismatch,
    PasteEdge::CancelUpload,
    PasteEdge::UploadFinishedWhileCancelling,
    PasteEdge::TakeDeferredReady,
    PasteEdge::TerminalReset,
];

pub fn paste_upload_graph() -> GraphSpec<PasteNode, PasteEdge> {
    GraphSpec {
        name: "PasteUpload",
        nodes: vec![
            NodeSpec {
                node: PasteNode::Idle,
                label: "Idle",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: PasteNode::Deferred,
                label: "Deferred",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskConfig],
            },
            NodeSpec {
                node: PasteNode::Uploading,
                label: "Uploading",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskConfig],
            },
            NodeSpec {
                node: PasteNode::Cancelling,
                label: "Cancelling",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: PasteNode::Idle,
                edge: PasteEdge::StartUpload,
                label: "StartUpload -> SpawnUpload(PasteGuard)",
                to: PasteNode::Uploading,
                is_fault: false,
            },
            EdgeSpec {
                from: PasteNode::Deferred,
                edge: PasteEdge::TakeDeferredReady,
                label: "TakeDeferred -> PasteText",
                to: PasteNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: PasteNode::Deferred,
                edge: PasteEdge::StartUpload,
                label: "StartUpload(replaces deferred)",
                to: PasteNode::Uploading,
                is_fault: false,
            },
            EdgeSpec {
                from: PasteNode::Deferred,
                edge: PasteEdge::TerminalReset,
                label: "TerminalReset -> clear deferred",
                to: PasteNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: PasteNode::Uploading,
                edge: PasteEdge::UploadOkMatch,
                label: "UploadCompleted(Ok, guard match) -> PasteText",
                to: PasteNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: PasteNode::Uploading,
                edge: PasteEdge::UploadOkInputMoved,
                label: "UploadCompleted(Ok, input moved) -> Defer",
                to: PasteNode::Deferred,
                is_fault: false,
            },
            EdgeSpec {
                from: PasteNode::Uploading,
                edge: PasteEdge::UploadFailed,
                label: "UploadCompleted(Err) -> Warn",
                to: PasteNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: PasteNode::Uploading,
                edge: PasteEdge::SpawnFailed,
                label: "SpawnFailed -> Warn",
                to: PasteNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: PasteNode::Uploading,
                edge: PasteEdge::StaleInstanceMismatch,
                label: "UploadCompleted(stale instance) -> drop",
                to: PasteNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: PasteNode::Uploading,
                edge: PasteEdge::CancelUpload,
                label: "CancelUpload -> CancelToken",
                to: PasteNode::Cancelling,
                is_fault: true,
            },
            EdgeSpec {
                from: PasteNode::Uploading,
                edge: PasteEdge::TerminalReset,
                label: "TerminalReset -> CancelToken",
                to: PasteNode::Idle,
                is_fault: true,
            },
            EdgeSpec {
                from: PasteNode::Cancelling,
                edge: PasteEdge::UploadFinishedWhileCancelling,
                label: "UploadCompleted(cancelling) -> Ack(Cancelled)",
                to: PasteNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: PasteNode::Cancelling,
                edge: PasteEdge::TerminalReset,
                label: "TerminalReset -> CancelToken",
                to: PasteNode::Idle,
                is_fault: true,
            },
        ],
    }
}

// ---------------------------------------------------------------------------
// 5. NotifyCore Graph (strict L1LocalUi ceiling)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotifyNode {
    Quiet,
    Working,
    Pending,
    AlertVisible,
    Muted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotifyEdge {
    ObserveWorking,
    ObserveBlocked,
    ObserveDone,
    ObserveIdle,
    TickBeforeDelay,
    TickAtDelay,
    TickBeforeTtl,
    TickAtTtl,
    TrailingBellWithinCooldown,
    ActivateAlert,
    DismissAlert,
    DisableHud,
    EnableHud,
}

pub const ALL_NOTIFY_EDGES: [NotifyEdge; 13] = [
    NotifyEdge::ObserveWorking,
    NotifyEdge::ObserveBlocked,
    NotifyEdge::ObserveDone,
    NotifyEdge::ObserveIdle,
    NotifyEdge::TickBeforeDelay,
    NotifyEdge::TickAtDelay,
    NotifyEdge::TickBeforeTtl,
    NotifyEdge::TickAtTtl,
    NotifyEdge::TrailingBellWithinCooldown,
    NotifyEdge::ActivateAlert,
    NotifyEdge::DismissAlert,
    NotifyEdge::DisableHud,
    NotifyEdge::EnableHud,
];

pub fn notify_core_graph() -> GraphSpec<NotifyNode, NotifyEdge> {
    let forbidden = &[
        StoreKind::DeskConfig,
        StoreKind::DeskScratchpadArchive,
        StoreKind::DeskInbox,
        StoreKind::PtyBytes,
        StoreKind::RemoteNetwork,
    ];
    GraphSpec {
        name: "NotifyCore",
        nodes: vec![
            NodeSpec {
                node: NotifyNode::Quiet,
                label: "Quiet",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: forbidden,
            },
            NodeSpec {
                node: NotifyNode::Working,
                label: "Working",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: forbidden,
            },
            NodeSpec {
                node: NotifyNode::Pending,
                label: "Pending",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: forbidden,
            },
            NodeSpec {
                node: NotifyNode::AlertVisible,
                label: "AlertVisible",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: forbidden,
            },
            NodeSpec {
                node: NotifyNode::Muted,
                label: "Muted",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: forbidden,
            },
        ],
        edges: vec![
            EdgeSpec {
                from: NotifyNode::Quiet,
                edge: NotifyEdge::ObserveWorking,
                label: "SessionObserved(Working)",
                to: NotifyNode::Working,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Quiet,
                edge: NotifyEdge::DisableHud,
                label: "PolicyUpdated(hud=false)",
                to: NotifyNode::Muted,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Working,
                edge: NotifyEdge::ObserveBlocked,
                label: "SessionObserved(Blocked, unfocused) -> Pending(settle)",
                to: NotifyNode::Pending,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Working,
                edge: NotifyEdge::ObserveDone,
                label: "SessionObserved(Done, unfocused) -> Pending(settle)",
                to: NotifyNode::Pending,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Working,
                edge: NotifyEdge::ObserveIdle,
                label: "SessionObserved(Idle)",
                to: NotifyNode::Quiet,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Working,
                edge: NotifyEdge::DisableHud,
                label: "PolicyUpdated(hud=false)",
                to: NotifyNode::Muted,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Pending,
                edge: NotifyEdge::TickBeforeDelay,
                label: "Tick(now < fire_at) -> keep waiting",
                to: NotifyNode::Pending,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Pending,
                edge: NotifyEdge::ObserveWorking,
                label: "SessionObserved(Working) -> quiet cancel",
                to: NotifyNode::Working,
                is_fault: true,
            },
            EdgeSpec {
                from: NotifyNode::Pending,
                edge: NotifyEdge::TickAtDelay,
                label: "Tick(now >= fire_at) -> SyncHud + Chime",
                to: NotifyNode::AlertVisible,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::Pending,
                edge: NotifyEdge::DisableHud,
                label: "PolicyUpdated(hud=false) -> cancel pending",
                to: NotifyNode::Muted,
                is_fault: true,
            },
            EdgeSpec {
                from: NotifyNode::AlertVisible,
                edge: NotifyEdge::TickBeforeTtl,
                label: "Tick(now < expires_at) -> keep card",
                to: NotifyNode::AlertVisible,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::AlertVisible,
                edge: NotifyEdge::TrailingBellWithinCooldown,
                label: "BEL within cooldown / same idle cycle -> L0",
                to: NotifyNode::AlertVisible,
                is_fault: true,
            },
            EdgeSpec {
                from: NotifyNode::AlertVisible,
                edge: NotifyEdge::TickAtTtl,
                label: "Tick(now >= expires_at) -> expire card",
                to: NotifyNode::Quiet,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::AlertVisible,
                edge: NotifyEdge::ActivateAlert,
                label: "Activate -> FocusSession + clear",
                to: NotifyNode::Quiet,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::AlertVisible,
                edge: NotifyEdge::DismissAlert,
                label: "Dismiss -> clear without focus steal",
                to: NotifyNode::Quiet,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::AlertVisible,
                edge: NotifyEdge::ObserveWorking,
                label: "SessionObserved(Working) -> auto-clear",
                to: NotifyNode::Working,
                is_fault: false,
            },
            EdgeSpec {
                from: NotifyNode::AlertVisible,
                edge: NotifyEdge::DisableHud,
                label: "PolicyUpdated(hud=false) -> immediate clear",
                to: NotifyNode::Muted,
                is_fault: true,
            },
            EdgeSpec {
                from: NotifyNode::Muted,
                edge: NotifyEdge::EnableHud,
                label: "PolicyUpdated(hud=true)",
                to: NotifyNode::Quiet,
                is_fault: false,
            },
        ],
    }
}

// ---------------------------------------------------------------------------
// 6. RecoveryCore Graph
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecoveryNode {
    Healthy,
    Probing,
    BackoffWaiting,
    Reattaching,
    AuthBlocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecoveryEdge {
    TriggerProbe,
    ProbeOk,
    ProbeErrStaleGen,
    ProbeErrCurrentGen,
    TickBeforeBackoffDue,
    TickAtBackoffDue,
    ReattachOk,
    ReattachLostAgain,
    ReattachNeedsLogin,
    ManualCancelHost,
}

pub const ALL_RECOVERY_EDGES: [RecoveryEdge; 10] = [
    RecoveryEdge::TriggerProbe,
    RecoveryEdge::ProbeOk,
    RecoveryEdge::ProbeErrStaleGen,
    RecoveryEdge::ProbeErrCurrentGen,
    RecoveryEdge::TickBeforeBackoffDue,
    RecoveryEdge::TickAtBackoffDue,
    RecoveryEdge::ReattachOk,
    RecoveryEdge::ReattachLostAgain,
    RecoveryEdge::ReattachNeedsLogin,
    RecoveryEdge::ManualCancelHost,
];

pub fn recovery_core_graph() -> GraphSpec<RecoveryNode, RecoveryEdge> {
    GraphSpec {
        name: "RecoveryCore",
        nodes: vec![
            NodeSpec {
                node: RecoveryNode::Healthy,
                label: "Healthy",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: RecoveryNode::Probing,
                label: "Probing",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: RecoveryNode::BackoffWaiting,
                label: "BackoffWaiting",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: RecoveryNode::Reattaching,
                label: "Reattaching",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: RecoveryNode::AuthBlocked,
                label: "AuthBlocked",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[
                    StoreKind::DeskConfig,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: RecoveryNode::Healthy,
                edge: RecoveryEdge::TriggerProbe,
                label: "NetworkChanged / SleepSkew -> StartProbe",
                to: RecoveryNode::Probing,
                is_fault: false,
            },
            EdgeSpec {
                from: RecoveryNode::Probing,
                edge: RecoveryEdge::ProbeOk,
                label: "ProbeFinished(Ok) -> clear backoff",
                to: RecoveryNode::Healthy,
                is_fault: false,
            },
            EdgeSpec {
                from: RecoveryNode::Probing,
                edge: RecoveryEdge::ProbeErrStaleGen,
                label: "ProbeFinished(stale gen) -> re-probe, never disconnect",
                to: RecoveryNode::Healthy,
                is_fault: true,
            },
            EdgeSpec {
                from: RecoveryNode::Probing,
                edge: RecoveryEdge::ProbeErrCurrentGen,
                label: "ProbeFinished(Err, current) -> DisconnectHostSessions",
                to: RecoveryNode::BackoffWaiting,
                is_fault: true,
            },
            EdgeSpec {
                from: RecoveryNode::BackoffWaiting,
                edge: RecoveryEdge::TickBeforeBackoffDue,
                label: "Tick(now < due_ms) -> WakeAfter only",
                to: RecoveryNode::BackoffWaiting,
                is_fault: false,
            },
            EdgeSpec {
                from: RecoveryNode::BackoffWaiting,
                edge: RecoveryEdge::TickAtBackoffDue,
                label: "Tick(now >= due_ms) -> RecoverRemote",
                to: RecoveryNode::Reattaching,
                is_fault: false,
            },
            EdgeSpec {
                from: RecoveryNode::BackoffWaiting,
                edge: RecoveryEdge::ManualCancelHost,
                label: "CancelHost -> clear backoff",
                to: RecoveryNode::Healthy,
                is_fault: true,
            },
            EdgeSpec {
                from: RecoveryNode::Reattaching,
                edge: RecoveryEdge::ReattachOk,
                label: "Session Running -> Healthy",
                to: RecoveryNode::Healthy,
                is_fault: false,
            },
            EdgeSpec {
                from: RecoveryNode::Reattaching,
                edge: RecoveryEdge::ReattachLostAgain,
                label: "Lost(transport) -> next backoff tier",
                to: RecoveryNode::BackoffWaiting,
                is_fault: true,
            },
            EdgeSpec {
                from: RecoveryNode::Reattaching,
                edge: RecoveryEdge::ReattachNeedsLogin,
                label: "Lost(needs_login) -> stop retrying",
                to: RecoveryNode::AuthBlocked,
                is_fault: true,
            },
            EdgeSpec {
                from: RecoveryNode::AuthBlocked,
                edge: RecoveryEdge::ManualCancelHost,
                label: "Manual reconnect / CancelHost",
                to: RecoveryNode::Healthy,
                is_fault: false,
            },
        ],
    }
}

// ---------------------------------------------------------------------------
// 7. OverlayCore Graph (Stacked Modal Isolation)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverlayNode {
    Terminal,
    PreeditOnly,
    SingleOverlay,
    StackedOverlays,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverlayEdge {
    StartPreedit,
    EndPreedit,
    OpenOverlay,
    StackOverlay,
    EscapeLayer,
    TerminalInputAllowed,
}

pub const ALL_OVERLAY_EDGES: [OverlayEdge; 6] = [
    OverlayEdge::StartPreedit,
    OverlayEdge::EndPreedit,
    OverlayEdge::OpenOverlay,
    OverlayEdge::StackOverlay,
    OverlayEdge::EscapeLayer,
    OverlayEdge::TerminalInputAllowed,
];

pub fn overlay_core_graph() -> GraphSpec<OverlayNode, OverlayEdge> {
    GraphSpec {
        name: "OverlayCore",
        nodes: vec![
            NodeSpec {
                node: OverlayNode::Terminal,
                label: "Terminal",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::PtyBytes],
                forbidden_writes: &[StoreKind::DeskConfig],
            },
            NodeSpec {
                node: OverlayNode::PreeditOnly,
                label: "PreeditOnly",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: OverlayNode::SingleOverlay,
                label: "SingleOverlay",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: OverlayNode::StackedOverlays,
                label: "StackedOverlays",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: OverlayNode::Terminal,
                edge: OverlayEdge::TerminalInputAllowed,
                label: "PrintableKey / Paste -> RouteToPty",
                to: OverlayNode::Terminal,
                is_fault: false,
            },
            EdgeSpec {
                from: OverlayNode::Terminal,
                edge: OverlayEdge::StartPreedit,
                label: "SetPreedit(true)",
                to: OverlayNode::PreeditOnly,
                is_fault: false,
            },
            EdgeSpec {
                from: OverlayNode::Terminal,
                edge: OverlayEdge::OpenOverlay,
                label: "Open Search / Panel / Drawer / Confirm",
                to: OverlayNode::SingleOverlay,
                is_fault: false,
            },
            EdgeSpec {
                from: OverlayNode::PreeditOnly,
                edge: OverlayEdge::EndPreedit,
                label: "SetPreedit(false) / Escape",
                to: OverlayNode::Terminal,
                is_fault: false,
            },
            EdgeSpec {
                from: OverlayNode::PreeditOnly,
                edge: OverlayEdge::OpenOverlay,
                label: "Open modal during IME",
                to: OverlayNode::SingleOverlay,
                is_fault: true,
            },
            EdgeSpec {
                from: OverlayNode::SingleOverlay,
                edge: OverlayEdge::StackOverlay,
                label: "Stack higher-priority overlay",
                to: OverlayNode::StackedOverlays,
                is_fault: false,
            },
            EdgeSpec {
                from: OverlayNode::SingleOverlay,
                edge: OverlayEdge::EscapeLayer,
                label: "Escape -> unwind to Terminal",
                to: OverlayNode::Terminal,
                is_fault: false,
            },
            EdgeSpec {
                from: OverlayNode::StackedOverlays,
                edge: OverlayEdge::EscapeLayer,
                label: "Escape -> unwind topmost layer only",
                to: OverlayNode::SingleOverlay,
                is_fault: false,
            },
        ],
    }
}

// ---------------------------------------------------------------------------
// 8. NetworkModeCore Graph (eBPF -> Env Fallback, Explicit TUN)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NetworkNode {
    Disabled,
    EnvActive,
    EbpfActive,
    TunActive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NetworkEdge {
    EnableEnv,
    ProbeAutoReady,
    ProbeAutoDegraded,
    ProbeTunReady,
    ProbeTunDegraded,
    DriverDropped,
    DisableOrRemove,
}

pub const ALL_NETWORK_EDGES: [NetworkEdge; 7] = [
    NetworkEdge::EnableEnv,
    NetworkEdge::ProbeAutoReady,
    NetworkEdge::ProbeAutoDegraded,
    NetworkEdge::ProbeTunReady,
    NetworkEdge::ProbeTunDegraded,
    NetworkEdge::DriverDropped,
    NetworkEdge::DisableOrRemove,
];

pub fn network_mode_graph() -> GraphSpec<NetworkNode, NetworkEdge> {
    GraphSpec {
        name: "NetworkModeCore",
        nodes: vec![
            NodeSpec {
                node: NetworkNode::Disabled,
                label: "Disabled",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: NetworkNode::EnvActive,
                label: "EnvActive",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: NetworkNode::EbpfActive,
                label: "EbpfActive",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
            NodeSpec {
                node: NetworkNode::TunActive,
                label: "TunActive",
                allowed_writes: &[StoreKind::LocalUi, StoreKind::RemoteNetwork],
                forbidden_writes: &[StoreKind::DeskConfig, StoreKind::PtyBytes],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: NetworkNode::Disabled,
                edge: NetworkEdge::EnableEnv,
                label: "ConfigureHost(enabled, Env) -> ApplyDriver(Env)",
                to: NetworkNode::EnvActive,
                is_fault: false,
            },
            EdgeSpec {
                from: NetworkNode::Disabled,
                edge: NetworkEdge::ProbeAutoReady,
                label: "ConfigureHost(Auto) + ProbeResult(ebpf_ready) -> Ebpf",
                to: NetworkNode::EbpfActive,
                is_fault: false,
            },
            EdgeSpec {
                from: NetworkNode::Disabled,
                edge: NetworkEdge::ProbeAutoDegraded,
                label: "ConfigureHost(Auto) + ProbeResult(!ebpf_ready) -> Env",
                to: NetworkNode::EnvActive,
                is_fault: true,
            },
            EdgeSpec {
                from: NetworkNode::Disabled,
                edge: NetworkEdge::ProbeTunReady,
                label: "ConfigureHost(Tun) + ProbeResult(tun_ready) -> Tun",
                to: NetworkNode::TunActive,
                is_fault: false,
            },
            EdgeSpec {
                from: NetworkNode::EnvActive,
                edge: NetworkEdge::ProbeAutoReady,
                label: "ConfigureHost(Auto) + ProbeResult(ebpf_ready) -> Ebpf",
                to: NetworkNode::EbpfActive,
                is_fault: false,
            },
            EdgeSpec {
                from: NetworkNode::EnvActive,
                edge: NetworkEdge::ProbeTunReady,
                label: "ConfigureHost(Tun) + ProbeResult(tun_ready) -> Tun",
                to: NetworkNode::TunActive,
                is_fault: false,
            },
            EdgeSpec {
                from: NetworkNode::EnvActive,
                edge: NetworkEdge::ProbeTunDegraded,
                label: "ConfigureHost(Tun) + ProbeResult(!tun_ready) -> Env",
                to: NetworkNode::EnvActive,
                is_fault: true,
            },
            EdgeSpec {
                from: NetworkNode::EnvActive,
                edge: NetworkEdge::DisableOrRemove,
                label: "Disable / RemoveHost -> ApplyDriver(Disabled)",
                to: NetworkNode::Disabled,
                is_fault: false,
            },
            EdgeSpec {
                from: NetworkNode::EbpfActive,
                edge: NetworkEdge::DriverDropped,
                label: "DriverDropped -> Env + NotifyDegraded",
                to: NetworkNode::EnvActive,
                is_fault: true,
            },
            EdgeSpec {
                from: NetworkNode::EbpfActive,
                edge: NetworkEdge::DisableOrRemove,
                label: "Disable / RemoveHost -> ApplyDriver(Disabled)",
                to: NetworkNode::Disabled,
                is_fault: false,
            },
            EdgeSpec {
                from: NetworkNode::TunActive,
                edge: NetworkEdge::DriverDropped,
                label: "DriverDropped -> Env + NotifyDegraded",
                to: NetworkNode::EnvActive,
                is_fault: true,
            },
            EdgeSpec {
                from: NetworkNode::TunActive,
                edge: NetworkEdge::DisableOrRemove,
                label: "Disable / RemoveHost -> ApplyDriver(Disabled)",
                to: NetworkNode::Disabled,
                is_fault: false,
            },
        ],
    }
}

/// Authoritative Mermaid blocks verified for zero drift against `docs/architecture.md`.
pub fn architecture_mermaid_blocks() -> Vec<(&'static str, String)> {
    vec![
        (
            "agent_pad_attachment",
            agent_pad_attachment_graph().to_mermaid(),
        ),
        (
            "agent_pad_delivery",
            agent_pad_delivery_graph().to_mermaid(),
        ),
        ("host_lifecycle", host_lifecycle_graph().to_mermaid()),
        ("recovery_core", recovery_core_graph().to_mermaid()),
        ("overlay_core", overlay_core_graph().to_mermaid()),
        ("network_mode", network_mode_graph().to_mermaid()),
        ("freeze_core", freeze_core_graph().to_mermaid()),
    ]
}

// ---------------------------------------------------------------------------
// 9. FreezeCore: Agent-First Workspace Freeze / Thaw Graph
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FreezeNode {
    Idle,
    Confirming,
    Draining,
    Frozen,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FreezeEdge {
    BeginFreeze,
    CancelFreeze,
    ConfirmFreeze,
    CommitSucceeded,
    CommitFailedCorrupt,
    ThawOrDismiss,
    LoadHealthyOrEmergency,
    LoadCorruptSnapshot,
    RepairCleared,
}

pub const ALL_FREEZE_EDGES: [FreezeEdge; 9] = [
    FreezeEdge::BeginFreeze,
    FreezeEdge::CancelFreeze,
    FreezeEdge::ConfirmFreeze,
    FreezeEdge::CommitSucceeded,
    FreezeEdge::CommitFailedCorrupt,
    FreezeEdge::ThawOrDismiss,
    FreezeEdge::LoadHealthyOrEmergency,
    FreezeEdge::LoadCorruptSnapshot,
    FreezeEdge::RepairCleared,
];

pub fn freeze_core_graph() -> GraphSpec<FreezeNode, FreezeEdge> {
    GraphSpec {
        name: "FreezeCore",
        nodes: vec![
            NodeSpec {
                node: FreezeNode::Idle,
                label: "Idle",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[
                    StoreKind::DeskConfig,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
            },
            NodeSpec {
                node: FreezeNode::Confirming,
                label: "Confirming",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[
                    StoreKind::DeskConfig,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
            },
            NodeSpec {
                node: FreezeNode::Draining,
                label: "Draining",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::DeskConfig,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskScratchpadArchive, StoreKind::DeskInbox],
            },
            NodeSpec {
                node: FreezeNode::Frozen,
                label: "Frozen",
                allowed_writes: &[
                    StoreKind::LocalUi,
                    StoreKind::DeskConfig,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
                forbidden_writes: &[StoreKind::DeskScratchpadArchive, StoreKind::DeskInbox],
            },
            NodeSpec {
                node: FreezeNode::Blocked,
                label: "Blocked",
                allowed_writes: &[StoreKind::LocalUi],
                forbidden_writes: &[
                    StoreKind::DeskConfig,
                    StoreKind::PtyBytes,
                    StoreKind::RemoteNetwork,
                ],
            },
        ],
        edges: vec![
            EdgeSpec {
                from: FreezeNode::Idle,
                edge: FreezeEdge::BeginFreeze,
                label: "BeginFreeze -> Confirming checklist",
                to: FreezeNode::Confirming,
                is_fault: false,
            },
            EdgeSpec {
                from: FreezeNode::Idle,
                edge: FreezeEdge::LoadHealthyOrEmergency,
                label: "LoadSnapshot(Ok) / EmergencyCommitted",
                to: FreezeNode::Frozen,
                is_fault: false,
            },
            EdgeSpec {
                from: FreezeNode::Idle,
                edge: FreezeEdge::LoadCorruptSnapshot,
                label: "LoadSnapshot(Err) -> refuse overwrite",
                to: FreezeNode::Blocked,
                is_fault: true,
            },
            EdgeSpec {
                from: FreezeNode::Confirming,
                edge: FreezeEdge::CancelFreeze,
                label: "CancelFreeze -> Idle",
                to: FreezeNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: FreezeNode::Confirming,
                edge: FreezeEdge::ConfirmFreeze,
                label: "ConfirmFreeze -> graceful SIGTERM/SIGHUP drain",
                to: FreezeNode::Draining,
                is_fault: false,
            },
            EdgeSpec {
                from: FreezeNode::Draining,
                edge: FreezeEdge::CancelFreeze,
                label: "CancelFreeze -> abort before commit",
                to: FreezeNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: FreezeNode::Draining,
                edge: FreezeEdge::CommitSucceeded,
                label: "AllDrained/CommitNow + CommitResult(Ok)",
                to: FreezeNode::Frozen,
                is_fault: false,
            },
            EdgeSpec {
                from: FreezeNode::Draining,
                edge: FreezeEdge::CommitFailedCorrupt,
                label: "CommitResult(Err) -> Blocked",
                to: FreezeNode::Blocked,
                is_fault: true,
            },
            EdgeSpec {
                from: FreezeNode::Frozen,
                edge: FreezeEdge::ThawOrDismiss,
                label: "Thaw (restore env + resume) / Dismiss -> Archive",
                to: FreezeNode::Idle,
                is_fault: false,
            },
            EdgeSpec {
                from: FreezeNode::Blocked,
                edge: FreezeEdge::RepairCleared,
                label: "RepairCleared / LoadSnapshot(Ok(None))",
                to: FreezeNode::Idle,
                is_fault: false,
            },
        ],
    }
}
