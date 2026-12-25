# Retty 架构与状态约束

本文定义 Retty（当前版本 `1.7.2`，Daemon 协议 `17`）的运行时拓扑、节点权限边界、持久化「唯一写者」矩阵、核心状态机与扩展规范。产品概念与交互详见 [产品设计](design.md)，跨平台验收清单见 [实现与验证](progress.md) 与 [终端兼容性](terminal-compatibility.md)。

---

## 1. 设计原则

Retty 桌面端采用纯 Rust + [Rune](https://github.com/anomalyco/rune) 渲染，借鉴 [Crux](https://github.com/redbadger/crux)（Elm/TEA + Sans-IO）的架构纪律将**业务控制面**与**外部 I/O / 渲染数据面**解耦，但不引入额外框架序列化层（高频终端网格与图片直接由渲染数据面零拷贝读取）。

全项目遵循 4 条硬约束：

1. **不可变优先**：能用不可变事实（Fact / Snapshot / Guard）或纯派生视图（Derived View）解释的行为，**绝不存成可变副本**。
2. **单一写者（Single Writer）**：每一份持久化数据在全系统内只允许**唯一一个节点**执行写入，其余节点只能读快照或发写意图。
3. **状态转移与副作用分离**：核心状态机独立在零 UI / 零 I/O / 零墙钟 crate [`retty-core`](../core/src/lib.rs) 中；所有外部动作以显式 `Effect` 返回，由 Shell 统一执行并将结果以不可变 `Event` 回送。
4. **控制面与数据面分离**：PTY 字节流、`retty-vt` 网格、`DrainBudget` 与 GPU 渲染缓存留在 Shell 数据面；Core 只消费不可变的终端控制面快照（存活、实例号、输入版本号、括号粘贴态等）。

### 1.1 核心立意与坚决不做清单（Core Thesis & Non-Goals）

**核心立意**：Retty 是一个**跨机器、持久化、专为「人 + 任意 CLI Agent」协作设计的原生终端工作区**。所有演进必须服务于三根不可替代的支柱：
1. **跨机持久传输与零配置部署**：原生低开销终端渲染 + SSH 自动部署单文件静态 `retty-daemon` + 多节点探测/跳板/镜面反射。
2. **人机友好展示与表达层**：标签归属的因果时间线草稿本（Markdown / LaTeX / Mermaid / SVG / 多媒体）、本地与远端收发箱、非抢焦悬浮通知与快捷切换。
3. **零厂商硬编码的开放 Agent 协议**：通过两层 Agent Trait（`retty hook` + 标准 `OSC 7501` / `OSC 9;4` / `OSC 9`/`777`/`99`/`BEL`）沉淀跨 Agent 共性机制，让任何 CLI Agent 都能自查文档、自助接入。

**坚决不做清单（防腐烂红线）**：
- **不做代码编辑器 / Diff Review / PR 审查面板**：不维护第二套 IDE、语法树或行级审阅系统，专注终端与结构化阅读/表达。
- **不做 Git Worktree 管理器**：分支与工作树隔离交给 Agent 自身或原生 Git 工具，Retty 只忠实承载 PTY 进程与目录上下文。
- **不做重型多 Agent 编排器 CLI**：不演化为带任务队列、调度树或私有代理池的编排框架；Agent 自治编排，Retty 只提供终端与协议基座。
- **不做内置浏览器 / 内嵌 WebView**：保持纯 Rust + Rune 的原生启动速度与极低内存占用。
- **绝不做厂商特定硬编码，绝不修改第三方 Agent 私有配置**：Daemon 仅提供通用机制（规范载荷字段 `is_subagent` / `parent_conversation_id` / `root_conversation_id`、`if_unbound` 保护、权威 `binding_id` 租约），绝不内置某家 Agent 的私有环境变量名、私有路径或私有 transcript 格式启发式规则。

---

## 2. 系统拓扑与五节点边界

整个系统划分为 **5 个职责单一的逻辑节点**，跨节点仅传递不可变消息（Intent / Effect / Fact / Snapshot）：

```mermaid
flowchart TB
  UI["1. Rune UI 层 (src/ui/ · 纯投影渲染 + 发出用户意图)"]

  subgraph Core["2. Desktop Core (core/ · retty-core 独立纯核 crate)"]
    AgentPad["AgentPadCore (agent_pad.rs · 租约 / 对话寻址 / 投递事务)"]
    HostLife["HostLifecycleCore (host_lifecycle.rs · 主机连接代际 / 订阅派生)"]
    PasteCore["PasteUploadCore (paste_guard.rs · 远端粘贴上传 / 延迟插入守卫)"]
    NotifyCore["NotifyCore (notify.rs · 多源状态汇流 / 边沿去噪通知)"]
    RecoveryCore["RecoveryCore (recovery.rs · 退避重连 / 休眠偏斜 / 代际探活)"]
    OverlayCore["OverlayCore (overlay.rs · 多层模态叠加 / PTY 零泄漏隔离)"]
    NetworkCore["NetworkModeCore (network_mode.rs · eBPF -> Env 优雅降级 / 显式 TUN 预留)"]
    FreezeCore["FreezeCore (freeze.rs · Agent 优先关机冻结 / 优雅退出 / 解冻)"]
  end

  subgraph Shell["3. Desktop Shell (src/app.rs · manage.rs · hosts.rs · storage.rs)"]
    TermRT["TerminalRuntime (terminal.rs · retty-vt · DrainBudget · 渲染数据面)"]
    HostRT["HostTransport (hosts.rs · deploy.rs · OpenSSH · retty-net 转发/共享)"]
    DaemonPort["DaemonClientPort (Notes / Agents / Outbox 订阅与 RPC)"]
    DiskIO["DiskAdapters (storage.rs · scratchpad/archive.rs · inbox/)"]
    TimerRT["Timer & Uploader (延迟回车计时 · 远端草稿暂存 · 剪贴板上传)"]
  end

  DeskDB["Desktop 持久化目录 (~/.config/retty 或 %LOCALAPPDATA%\\Retty)"]

  subgraph Remote["本地 / 远端主机 (Unix Socket / SSH 转发隧道 / Mesh Relay)"]
    Daemon["4. Retty Daemon (daemon/ · 协议 17 · pty-holder 进程池)"]
    DaemonDB["Daemon 持久化目录 (~/.retty/remote/ · agents.json · PREFS.md · notes · outbox · cache)"]
  end

  Agent["5. External Agent (Agent Trait 轻适配 · retty hook CLI · 零本地凭证缓存)"]

  UI -- "UserIntent" --> Core
  Core -- "只读状态 / 派生视图" --> UI
  TermRT -. "只读屏幕句柄 (零拷贝渲染)" .-> UI

  Core -- "Effect 指令 (不可变)" --> Shell
  Shell -- "Fact Event (不可变)" --> Core

  DiskIO -- "唯一写者" --> DeskDB
  HostRT <-- "SSH ControlMaster / 独立 Forward & SOCKS 通道" --> Daemon
  DaemonPort <-- "Unix Socket / SSH 转发 Socket (协议 17)" --> Daemon
  TermRT <-- "PTY 帧流 / 输入字节" --> Daemon

  Daemon -- "唯一写者" --> DaemonDB
  Agent -- "CLI RPC (带 session_id + binding_id)" --> Daemon
```

### 2.1 五节点权限契约

| 节点 | 代码位置 | 允许做的事 | 严格禁止的事 |
| :--- | :--- | :--- | :--- |
| **1. Rune UI** | [`src/ui/`](../src/ui.rs) | 读取只读状态与派生视图；直读 `TerminalRuntime` 屏幕句柄渲染；将用户操作转为意图；维护纯视觉临时态（弹簧、hover 坐标、IME 组合态） | 禁止直接写磁盘、发 RPC、spawn 线程或直接写 PTY；禁止在 UI 闭包里塞业务修补逻辑 |
| **2. Desktop Core** | [`core/src/`](../core/src/lib.rs) (`retty-core`) | 纯同步 `step(event, now) -> Vec<Effect>`；维护 Agent 租约、对话寻址、投递事务、主机连接代际、粘贴上传守卫、断线重连探活与模态优先级；提供只读派生查询 | 禁止任何 I/O（`std::fs`、socket、SSH、线程）；禁止调用系统墙钟 `Instant::now()` / `SystemTime::now()`；禁止依赖 `rune`/`tokio`/`portable-pty`/`retty-daemon` |
| **3. Desktop Shell** | [`src/app.rs`](../src/app.rs)、[`src/manage.rs`](../src/manage.rs)、[`src/hosts.rs`](../src/hosts.rs)、[`src/terminal.rs`](../src/terminal.rs) | 执行 Core 下发的 `Effect`（SSH、Daemon RPC/订阅、落盘、上传、定时唤醒、向 PTY 粘贴/发送字节）；管理 `retty-vt` 与 `DrainBudget`；把结果封装为不可变 `Event` 回传 Core | 禁止绕过 Core 擅自关闭草稿本、取消投递或决策重试；禁止把状态机守卫条件重复散落在 `poll()` 或工作线程里 |
| **4. Retty Daemon** | [`daemon/src/`](../daemon/src/lib.rs) | 单机权威管理 PTY 生命周期（`pty-holder`）、`AgentRegistry`（颁发与校验 `binding_id`、维护 `AgentRunState`）、`retty hook` 公共生命周期运行时、`Notes` 窗口与历史分页、`PREFS.md`、`outbox`/`cache`、Mesh 转发 | 不做桌面 UI 偏好决策；不信任客户端自选 `binding_id`；**零厂商硬编码**，不修改第三方 Agent 配置文件 |
| **5. External Agent (Trait Impl)** | 外部 Agent + `retty hook` CLI | 自查自身文档与配置规范，将宿主支持的生命周期事件映射到 `retty hook <start\|turn\|stop\|end>`（不支持的项按 Skill 显式降级）；必要时做极薄 JSON 字段归一化 | 禁止维护易漂移的本地 `.owner` / `binding-*.json` 缓存；禁止跨 PTY 借用上下文；禁止绕过 `retty hook` / `binding_id` 降级写具名对话 |

### 2.2 持久化存储「唯一写者」矩阵

| 持久化文件 / 目录 | 位置 | 唯一写者 | 约束 |
| :--- | :--- | :--- | :--- |
| `config.json` / `state.json` / `freeze.json` | Desktop 配置目录 | [`src/storage.rs`](../src/storage.rs) | 后台合并写入，同目录唯一临时文件 `fsync` + 原子替换 + 父目录 `fsync`；配置损坏时切临时工作区，`freeze.json` 损坏时进入 `Blocked` 不覆盖用户原文件 |
| `scratchpads/<sha256>.json` | Desktop 配置目录 | [`src/scratchpad/archive.rs`](../src/scratchpad/archive.rs) | 主键为 `sha256(host \0 conversation)`；匿名 PTY 永不落盘；加载损坏时标记 `Blocked` 拒绝空稿覆写 |
| `inbox/<id>/receipt.json`、`sent.json` | Desktop 收发目录 | [`src/inbox/disk.rs`](../src/inbox/disk.rs) / [`src/inbox/changes.rs`](../src/inbox/changes.rs) | 仅响应收发流程写入；收件后强制校验字节长度与 SHA-256；`sent.json` 损坏时标 `sent_blocked` 拒绝静默覆写 |
| `agents.json`、`PREFS.md`、`daemon.sock.notes/`、`outbox/`、`cache/` | 各机 Daemon 目录 | [`daemon/src/agents.rs`](../daemon/src/agents.rs) / [`notes.rs`](../daemon/src/notes.rs) / [`transfer.rs`](../daemon/src/transfer.rs) | 桌面端只能通过协议 16 RPC 与订阅读写；`PrefsStore`/`AgentRegistry` 全程锁内使用唯一 0600 临时文件 + 文件与父目录 `fsync` 原子替换；损坏或超限时进入 `blocked` 拒写原文件 |

### 2.3 状态四分类红线

新增任何状态字段前，按优先级从高到低化简：

| 优先级 | 类型 | 定义 | Retty 实例 | 约束 |
| :---: | :--- | :--- | :--- | :--- |
| 1 | **不可变事实（Immutable Fact）** | 外部快照或一次性令牌 | `TerminalSnapshot`、`AgentLeaseSource`、`HostGeneration`、`TargetGuard`、`PasteGuard`、`StoredNote` | 创建后永不就地修改，只整体替换或丢弃 |
| 2 | **纯派生视图（Derived View）** | 由权威状态纯函数计算 | `PadKey`、`scratchpad_available`、`TimelineStep`（同轮多段 AI 回复自动合并）、未读数、期望订阅集 | **严禁存成冗余可变 Map 或靠 `poll()` 事后修补** |
| 3 | **持久化权威状态（Persistent）** | 跨重启保留的业务数据 | `AppConfig`、`RuntimeState`、`SessionPad` 归档、收发收据、Daemon 注册表与 Notes | 仅由唯一写者原子替换落盘 |
| 4 | **局部临时可变状态（Ephemeral）** | 性能/渲染/交互缓冲 | `retty-vt` 网格、`DrainBudget`、光标弹簧、`image_cache`、拖拽坐标、IME 预编辑 | 严禁反向驱动业务状态决策 |

---

## 3. 已落地的八大零 I/O 核心状态机（`core/src/` · `retty-core`）

桌面端最易出现竞态、串台、重连失步、模态穿透、透明网络驱动降级、通知轰炸与关机冻结/解冻的 8 条链路已全部收敛到独立零依赖 crate [`retty-core`](../core/src/lib.rs)，所有模块均配备声明式 `GraphSpec`（Tarjan `SCC=1` 死胡同机检 + 节点级 Store 权限 + Mermaid 零漂移校验）、覆盖引导随机行走（90% 合法/故障边 + 10% 非法边全覆盖）与严格 1-minimal `ddmin` 自动缩减。

### 3.1 `AgentPadCore`（[`core/src/agent_pad.rs`](../core/src/agent_pad.rs)）

Core **不猜测第三方 Agent 进程内部状态**，而是将终端上的 Agent 交互拆成两个正交状态机 + 对话主键寻址（远程暂存状态严格按终端 ID 隔离，单标签慢网上传绝不阻塞兄弟标签）：

- **主键寻址（`PadKey`）**：具名对话草稿直接以 `PadKey::Conversation(ConversationId { host, conversation })` 存放，匿名终端以 `PadKey::Pty(terminal)` 存放。切换对话或新 PTY 接管（A → B → A）只切换引用指针，不再在多张 Map 间来回搬运草稿。
- **同轮回复合并（`TimelineStep`）**：[`src/scratchpad.rs`](../src/scratchpad.rs) 以用户发送/捕获消息为轮次边界，将两次用户输入之间 AI 连续输出的多段 `note` 按单调时间轴合并到同一 `TimelineStep.notes: Vec<StoredNote>` 中展示。

#### (A) 终端 Agent 租约状态机（`TerminalAttachment` · 由 `core/src/graphs.rs` 自动校验零漂移）

<!-- BEGIN GENERATED MERMAID: agent_pad_attachment -->
```mermaid
stateDiagram-v2
  [*] --> Unbound
  Unbound --> PtyOnly: Sync(session_id, healthy)
  Unbound --> Conversation: Sync(session_id + conv + binding_id)
  PtyOnly --> Conversation: Sync(upgrade -> LoadPad + FetchHistory)
  PtyOnly --> Unbound: [fault] Revoke / Unhealthy / TerminalClosed
  Conversation --> Conversation: Sync(switch conv or binding_id -> Save + Load + Fetch)
  Conversation --> Unbound: [fault] Revoke / Takeover / Unhealthy / TerminalClosed
```
<!-- END GENERATED MERMAID: agent_pad_attachment -->

#### (B) 投递、损坏归档隔离与延迟提交事务状态机（`DeliveryTransaction` + `TargetGuard` · 自动校验零漂移）

所有防误发、防串台守卫收敛为不可变令牌 `TargetGuard { terminal, session_instance, input_version, writer_id, payload_fingerprint }`：

<!-- BEGIN GENERATED MERMAID: agent_pad_delivery -->
```mermaid
stateDiagram-v2
  [*] --> Unbound
  Unbound --> LocalDraft: OpenPad (unbound live terminal, zero disk archive)
  LocalDraft --> LocalDraft: DeliverDraft(unbound) -> Paste + Enter (zero archive)
  LocalDraft --> Idle: Sync(conv) -> keep open + AdoptLocalPad + LoadPad
  LocalDraft --> Unbound: ClosePad / TerminalClosed
  Unbound --> Idle: Sync + PadLoaded(Ok) + OpenPad / AutoOpen
  Idle --> BlockedArchive: [fault] PadLoaded(Failed) -> Blocked
  Idle --> AwaitingEnter: DeliverDraft(local, auto_submit) -> PasteCommitted
  Idle --> StagingRemote: DeliverDraft(remote) -> StageRemoteDraft
  Idle --> Unbound: [fault] Revoke / TerminalClosed
  BlockedArchive --> Idle: Sync(healthy conv) -> zero SavePad on blocked
  BlockedArchive --> Unbound: [fault] Revoke / TerminalClosed -> zero SavePad
  StagingRemote --> AwaitingEnter: DraftStaged(Ok, guard match) -> PasteCommitted
  StagingRemote --> Idle: [fault] DraftStaged(Err) -> Warn
  StagingRemote --> Idle: [fault] DraftStaged(stale TargetGuard) -> Warn
  StagingRemote --> Unbound: [fault] Revoke / TerminalClosed -> Cancel
  AwaitingEnter --> AwaitingEnter: Tick(clock < fire_at) -> WakeAfter only
  AwaitingEnter --> Idle: Tick(clock >= fire_at, guard match) -> SendEnter
  AwaitingEnter --> Idle: [fault] Tick(input_version changed) -> silent abort
  AwaitingEnter --> Unbound: [fault] Revoke / TerminalClosed -> abort Enter
```
<!-- END GENERATED MERMAID: agent_pad_delivery -->

### 3.2 `HostLifecycleCore`（[`core/src/host_lifecycle.rs`](../core/src/host_lifecycle.rs)）

以显式三态（`Idle` / `Attached` / `Detached`）区分 **接入（`Attach`）**、**后台分离（`Detach`）** 与 **终止任务并断开（`Kill`）**，并为每台主机维护单调递增的不可变代际快照 `HostGeneration { host, machine_name, generation, identity: HostIdentity { socket, daemon_pid, daemon_protocol, daemon_build } }`：

- **`Attach`**：从 `Idle` 或 `Detached` 接入主机并启动订阅；当从 `Detached → Attached` 恢复时确定性发出 `reseed_notify: true`，由 Shell 静默重建通知基线而不补发离线旧通知。`Attached` 下同 `identity` 与 `machine_name` 保持幂等 L0 空转。
- **`DaemonUpgraded` / `RouteSwitched`**：**强制推进代际**并发出 `HostEffect::Watch { force_restart: true, reseed_notify: false }`，彻底消除原地升级 daemon（复用同一 Unix socket 路径）后 `Inbox` / `Scratchpad` 订阅静默失联的隐患。
- **`Detach`**：仅在 `Attached` 下转移至 `Detached`，停止本地订阅并静默通知，远端 daemon 任务继续在后台运行。
- **`Kill`**：可从 `Attached` 或 `Detached` 转移至 `Idle`，关闭远端/挂起任务、移除本地标签并清空通知（保留服务器配置本身）。

<!-- BEGIN GENERATED MERMAID: host_lifecycle -->
```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> Attached: Attach -> Watch(gen+1, force=false, reseed=false)
  Attached --> Attached: Attach(same identity) -> L0 no-op
  Attached --> Attached: Attach(new identity) -> Watch(gen+1, force=true)
  Attached --> Attached: [fault] DaemonUpgraded(same socket) -> Watch(gen+1, force=true)
  Attached --> Attached: [fault] RouteSwitched -> Watch(gen+1, force=true)
  Attached --> Detached: Detach -> stop watchers + silence alerts (remote tasks keep running)
  Detached --> Attached: Attach -> Watch(gen+1, force=false, reseed=true)
  Attached --> Idle: [fault] Kill -> close remote tasks + remove tabs + purge alerts
  Detached --> Idle: [fault] Kill -> clear dormant tasks/tabs + purge alerts
```
<!-- END GENERATED MERMAID: host_lifecycle -->

### 3.3 `PasteUploadCore`（[`core/src/paste_guard.rs`](../core/src/paste_guard.rs)）

使用不可变 `PasteGuard { terminal, session_instance, input_version, job_id }` 统一管理剪贴板截图/文件拖拽的远端上传与延迟插入：

- 上传完成（`PasteEvent::UploadCompleted`）时严格比对目标终端仍存活且 `session_instance` 一致：若终端当前可接收且 `input_version` 未变化，直接发出 `PasteEffect::PasteText`；若用户期间继续打字、切到后台或正在 IME 组字，则暂存到 `deferred` 等待用户在标签栏手动点击插入；若终端已销毁或会话重置，直接丢弃，绝不串台。

### 3.4 `NotifyCore`（[`core/src/notify.rs`](../core/src/notify.rs)）

汇流多源状态信号（Daemon Hook `AgentRunState` + 终端标准 `OSC 7501` / `OSC 9;4` 状态序列 + 终端标准 `OSC 9` / `OSC 777` / `OSC 99` / `BEL` 关注信号），以纯零 I/O 状态机执行边沿去噪通知：

- **不信任终端任意文本**：终端序列仅产出类型化状态或计数，绝不将不可信终端文本直接渲染进桌面悬浮窗（HUD 仅展示受信任的机器名、标签名、已注册 Agent 名与状态徽章）。
- **边沿触发、Herdr 静止延迟与多源去重**：非聚焦/后台会话发生 `Working → Blocked/Done/Error` 或新增关注信号时先进入待定态（`Pending`）：`Done`/`Bell` 默认等待 **5 秒**（可调为 `0 / 3 / 5 / 10s`），`Blocked`/`Error` 使用 **1 秒**防抖；期间若会话恢复 `Working` 或用户切回该标签，则静默取消不弹窗不响铃。同一次空闲周期内最多提醒一次（`notified_idle_cycle`）；可选仅保留阻塞与报错（`NotifyScope::ImportantOnly`）；同会话 `2 s` 内已有结构化状态时吞掉伴随 `BEL`；全局提示音 `0.8 s` 限频；最多叠放 3 张悬浮卡（优先保留 `Blocked` 卡）；点击悬浮卡唤醒主窗口并直达目标 `(page_id, session_id)`，聚焦或恢复 `Working` 时自动消卡。
- **影响半径硬上限 `L1`**：只返回 `SyncHud`、`PlayChime`、`FocusSession`、`WakeAfter`，永不触及磁盘或 PTY/网络，由 [`src/notify/`](../src/notify/mod.rs) 薄适配器驱动 Rune 原生悬浮 Overlay（`OverlayInput::Regions` + `KeyPolicy::None`）与纯 Rust 合成轻柔提示音（`rune::AudioOutput`）。

### 3.5 `RecoveryCore`（[`core/src/recovery.rs`](../core/src/recovery.rs)）

将 [`src/app/recovery.rs`](../src/app/recovery.rs) 中的退避计时（`1/2/5/10/30/60s`）、休眠唤醒单调/墙钟偏斜检测、每主机共享远端退避、单本机串行重挂、认证失败（`needs_login`）熔断与 `probe_id` 代际校验全部收口为零墙钟纯状态机（Shell 只负责把 `Instant::elapsed` 转毫秒并执行 `RecoveryEffect`）：

<!-- BEGIN GENERATED MERMAID: recovery_core -->
```mermaid
stateDiagram-v2
  [*] --> Healthy
  Healthy --> Probing: NetworkChanged / SleepSkew -> StartProbe
  Probing --> Healthy: ProbeFinished(Ok) -> clear backoff
  Probing --> Healthy: [fault] ProbeFinished(stale gen) -> re-probe, never disconnect
  Probing --> BackoffWaiting: [fault] ProbeFinished(Err, current) -> DisconnectHostSessions
  BackoffWaiting --> BackoffWaiting: Tick(now < due_ms) -> WakeAfter only
  BackoffWaiting --> Reattaching: Tick(now >= due_ms) -> RecoverRemote
  BackoffWaiting --> Healthy: [fault] CancelHost -> clear backoff
  Reattaching --> Healthy: Session Running -> Healthy
  Reattaching --> BackoffWaiting: [fault] Lost(transport) -> next backoff tier
  Reattaching --> AuthBlocked: [fault] Lost(needs_login) -> stop retrying
  AuthBlocked --> Healthy: Manual reconnect / CancelHost
```
<!-- END GENERATED MERMAID: recovery_core -->

### 3.6 `OverlayCore`（[`core/src/overlay.rs`](../core/src/overlay.rs)）

将 `AppState` 的 8 类重叠瞬态浮层（`ConfirmDelete`、`ConfirmClose`、`PendingPaste`、`PendingFileSend`、`Panel`、`ToolsDrawer`、`Rename`、`Search`、`Scratchpad` 及 `IME preedit`）统一投影为不可变 `OverlaySnapshot` 与纯优先级状态机，由唯一真源推导 `can_paste_to_terminal()`、`allows_terminal_keystrokes()` 与 `blocks_drop_hover()`：

<!-- BEGIN GENERATED MERMAID: overlay_core -->
```mermaid
stateDiagram-v2
  [*] --> Terminal
  Terminal --> Terminal: PrintableKey / Paste -> RouteToPty
  Terminal --> PreeditOnly: SetPreedit(true)
  Terminal --> SingleOverlay: Open Search / Panel / Drawer / Confirm
  PreeditOnly --> Terminal: SetPreedit(false) / Escape
  PreeditOnly --> SingleOverlay: [fault] Open modal during IME
  SingleOverlay --> StackedOverlays: Stack higher-priority overlay
  SingleOverlay --> Terminal: Escape -> unwind to Terminal
  StackedOverlays --> SingleOverlay: Escape -> unwind topmost layer only
```
<!-- END GENERATED MERMAID: overlay_core -->

### 3.7 `NetworkModeCore`（[`core/src/network_mode.rs`](../core/src/network_mode.rs)）与可选隔离 eBPF 透明网络层

网络共享的传输底座仍是现有桌面端 SSH `-R` 混合反向代理（[`net/src/proxy.rs`](../net/src/proxy.rs)），但驱动选择与权限边界严格分层隔离：

- **纯核决策（`NetworkModeCore`）**：默认 `Auto` 仅在远端显式安装并探活 `retty-net-helper` 时升级为 Linux cgroup v2 `eBPF`，否则直接优雅降级为无特权 `Env`（`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`），**永不静默进入 `Tun`**（避免破坏 `sudo` 与宿主机 `127.0.0.1` 语义）；所有异步探活回调必须携带不可变 `probe_id` 版本栅栏。
- **无特权公共算子层（`retty-net` + `retty-daemon`）**：Fake-IP DNS（`198.18.0.0/15`、[`net/src/fake_dns.rs`](../net/src/fake_dns.rs)）、IP 旁路分类与 TCP 透明桥接（[`net/src/transparent.rs`](../net/src/transparent.rs)）及 Daemon 侧客户端（[`daemon/src/net_driver.rs`](../daemon/src/net_driver.rs)）全程保持 `#![forbid(unsafe_code)]` 与静态 musl 兼容，默认直连回环（`127.0.0.0/8`、`::1`）、RFC1918 私网、链路本地与多播地址。
- **隔离可选特权辅助进程（[`net-helper/`](../net-helper/src/main.rs) · `retty-net-helper`）**：与 `retty-daemon` 完全隔离的独立 Linux 二进制，仅在用户显式执行 `sudo retty-net-helper install` 时安装，绝不改写全局 `iptables` 或 `/etc/resolv.conf`，所有 BPF 挂点严格限定在 `/sys/fs/cgroup/retty.slice/session-<uid>-<id>`，每次 RPC 通过内核 `SO_PEERCRED` + `/proc/<pid>` UID 校验防止跨用户越权。

<!-- BEGIN GENERATED MERMAID: network_mode -->
```mermaid
stateDiagram-v2
  [*] --> Disabled
  Disabled --> EnvActive: ConfigureHost(enabled, Env) -> ApplyDriver(Env)
  Disabled --> EbpfActive: ConfigureHost(Auto) + ProbeResult(ebpf_ready) -> Ebpf
  Disabled --> EnvActive: [fault] ConfigureHost(Auto) + ProbeResult(!ebpf_ready) -> Env
  Disabled --> TunActive: ConfigureHost(Tun) + ProbeResult(tun_ready) -> Tun
  EnvActive --> EbpfActive: ConfigureHost(Auto) + ProbeResult(ebpf_ready) -> Ebpf
  EnvActive --> TunActive: ConfigureHost(Tun) + ProbeResult(tun_ready) -> Tun
  EnvActive --> EnvActive: [fault] ConfigureHost(Tun) + ProbeResult(!tun_ready) -> Env
  EnvActive --> Disabled: Disable / RemoveHost -> ApplyDriver(Disabled)
  EbpfActive --> EnvActive: [fault] DriverDropped -> Env + NotifyDegraded
  EbpfActive --> Disabled: Disable / RemoveHost -> ApplyDriver(Disabled)
  TunActive --> EnvActive: [fault] DriverDropped -> Env + NotifyDegraded
  TunActive --> Disabled: Disable / RemoveHost -> ApplyDriver(Disabled)
```
<!-- END GENERATED MERMAID: network_mode -->

### 3.8 `FreezeCore`（[`core/src/freeze.rs`](../core/src/freeze.rs)）· Agent 优先关机冻结与一键解冻

关机或重启远端主机前，由用户主动触发冻结（或由系统关机延迟钩子兜底）进入受单调 `freeze_id` 栅栏保护的优雅冻结事务：

- **优雅退出，绝不静默强杀**：对 Agent 标签发送 `SIGTERM`、对空闲 Shell 发送 `SIGHUP`；超时仅触发 `DrainTimedOut` 交由用户决策（继续等待 / 立即提交 / 取消），绝不隐式 `SIGKILL`。
- **Agent 环境精准捕获 + 脱敏红线**：由 `retty hook` / `retty register` 在 Agent 实际子进程上下文中捕获安全环境增量（`path_prepend` + 非敏感工具链/项目 `vars`），强制过滤凭据变量（`*KEY*`/`*TOKEN*`/`*SECRET*`/`*PASS*`/`*AUTH*`/`*CREDENTIAL*`/`*PRIVATE*`/`*COOKIE*`/`DATABASE_URL`）及 `RETTY_*`/瞬态系统变量。
- **损坏免疫与一次性消费**：`freeze.json` 由 `src/storage.rs` 单一写者以 `0600` 权限原子落盘，损坏时进入 `Blocked` 拒绝覆写原字节；解冻或忽略后归档消费，避免后续普通重启重复误拉起。

<!-- BEGIN GENERATED MERMAID: freeze_core -->
```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> Confirming: BeginFreeze -> Confirming checklist
  Idle --> Frozen: LoadSnapshot(Ok) / EmergencyCommitted
  Idle --> Blocked: [fault] LoadSnapshot(Err) -> refuse overwrite
  Confirming --> Idle: CancelFreeze -> Idle
  Confirming --> Draining: ConfirmFreeze -> graceful SIGTERM/SIGHUP drain
  Draining --> Idle: CancelFreeze -> abort before commit
  Draining --> Frozen: AllDrained/CommitNow + CommitResult(Ok)
  Draining --> Blocked: [fault] CommitResult(Err) -> Blocked
  Frozen --> Idle: Thaw (restore env + resume) / Dismiss -> Archive
  Blocked --> Idle: RepairCleared / LoadSnapshot(Ok(None))
```
<!-- END GENERATED MERMAID: freeze_core -->

### 3.9 Agent Trait 与 Daemon 公共 Hook 运行时（[`daemon/src/hook.rs`](../daemon/src/hook.rs)）

Retty 对第三方 CLI Agent 采用**两层 Trait 契约**，严禁在 Daemon 内硬编码任何特定 Agent 名称或私有路径：

1. **Agent 侧（Trait 实现）**：由 `retty skill --setup`（[`daemon/src/skill.rs`](../daemon/src/skill.rs)）要求 Agent 先自查自身官方文档与配置格式，决定哪些生命周期事件可原生接入 `retty hook <start|turn|stop|end>`，不支持的事件按契约显式降级（如 `manual-note` / `skill-read`）。
2. **Daemon 侧（公共 Hook 运行时）**：[`daemon/src/hook.rs`](../daemon/src/hook.rs) 通过零 I/O 纯规划器 `plan_hook_action` + 薄执行器 `execute_hook`，把所有跨 Agent 共性不变量收口为单一真源：
   - **Retty 外 `<1 ms` fail-open 空转**与 **`retty-verify` 合成探针隔离**（零脏写 `AgentRegistry`）。
   - **通用机制级子代理防抢占**（仅消费规范载荷字段 `is_subagent` / `parent_conversation_id` / `root_conversation_id` / `subagent` 事件名，辅以未验证 `start` 的 `if_unbound` 保护与 Daemon 权威 `binding_id` 租约；各厂商私有子代理信号由 Agent 自身薄适配归一化，Daemon 零硬编码）。
   - **权威 `binding_id` 实时查表**（彻底消除易漂移的宿主本地绑定缓存文件），在 `turn` 时自动自愈，在 `stop` / `end` 时拒绝过期或被接管对话。
   - **权威 `AgentRunState`**（`Idle` / `Working` / `Blocked` / `Done`）随协议 16 `AgentProfile` 向桌面端实时广播，并在 `ensure` 状态更新时完整保留既有 `binding_id` 与验证 `checks`。

---

## 4. Workspace 模块分层与平台边界

| Crate / 目录 | 职责 | 平台支持 |
| :--- | :--- | :--- |
| 根 crate [`src/`](../src/main.rs) | Rune 桌面客户端、Shell 协调器、终端渲染、草稿本、收发箱与自动更新 | macOS / Linux / Windows（Windows 仅本地 ConPTY + 普通 SSH，不含托管 daemon / 收发箱 / 反向共享） |
| [`core/`](../core/src/lib.rs) (`retty-core`) | 纯同步、零 I/O、零墙钟、零 UI 依赖的六大控制面状态机，以及 `harness`/`graphs` 声明式图行走与 `ddmin` 缩减底座 | 全平台 |
| [`vt/`](../vt/src/lib.rs) (`retty-vt`) | 零 UI 依赖的 VT100/ANSI/OSC 解析器、逻辑行软折行重排、DEC 2027 字素簇、DEC 2026 同步刷新 | 全平台 |
| [`net/`](../net/src/lib.rs) (`retty-net`) | `#![forbid(unsafe_code)]`；URL 识别与回环重写、按需 SSH 端口转发（含 Windows `0.0.0.0` 独占探活）、反向 SOCKS/HTTP 混合代理、Fake-IP DNS 与透明桥接、Mesh Relay | 全平台 |
| [`net-helper/`](../net-helper/src/main.rs) (`retty-net-helper`) | 可选、隔离的 Linux cgroup v2 eBPF 透明网络辅助进程（显式 `sudo retty-net-helper install` 启用、`SO_PEERCRED` 鉴权、零全局路由/DNS 污染） | Linux（其余平台编译为轻量存根） |
| [`daemon/`](../daemon/src/lib.rs) (`retty-daemon`) | 协议 `17` 会话守护进程、`pty-holder` 进程池、`AgentRegistry`、Notes 历史存储、`outbox`/`cache`、无特权网络驱动客户端、CLI 入口 | Unix（macOS / Linux，支持静态 musl 嵌入桌面端） |

---

## 5. 状态 × 命令 × 影响范围契约测试体系

仅靠零散示例测试很难拦截「非预期状态下收到合法命令」或「副作用泄漏到无关标签/主机」的隐性 Bug。Retty 利用无副作用核心与清晰节点边界，将核心测试升级为**三层可机检契约**：

1. **状态 × 命令穷尽矩阵（State × Command Matrix）**：针对每个规范控制面状态与每一类命令/事件变体，显式断言处置方式（允许转移 / 幂等空转 / 守卫拒绝）、目标状态与精确 `Vec<Effect>`；并配合 12,000 步覆盖率门禁探索，强制覆盖所有可达 `(StateBucket, CommandKind)` 组合。
2. **纵向影响半径分级（Blast Radius `L0`–`L3`）**：所有 `Effect` 在 [`src/core/contracts.rs`](../src/core/contracts.rs) 中通过**无通配符的穷尽 `match`** 归类——未来新增任何 `Effect` 时编译器会强制登记其影响级别与目标提取函数：

| 级别 | 影响范围 | 对应 Effect / 动作 | 强制红线 |
| :---: | :--- | :--- | :--- |
| **L0** | 仅状态机内部内存 | 空 `Vec<Effect>`（纯内存更新或幂等忽略） | 重复同身份 `Connected`、重复 `Disconnected`、过期 `PasteCommitted`、`Unbound` 下 `OpenPad` |
| **L1** | 仅本机 UI 反馈 / 调度 | `Acknowledge`、`Warn`、`ArchiveError`、`FocusTerminal`、`ClearPadUiState`、`WakeAfter` | 任何失效/失配的异步回调（`DraftStaged`、`UploadCompleted`、`Tick`）、弹窗/确认框期间按键、重复 `CancelUpload` 最高不得超过 L1 |
| **L2** | 触及本机唯一写者持久化 | `LoadPad`、`SavePad`、`CancelPadUploads` | `ArchiveState::Blocked`（加载损坏）时严禁产出 `SavePad` |
| **L3** | 触及 PTY 字节或远端主机/网络 | `PasteAndCommit`、`StageLocalAndPaste`、`StageRemoteDraft`、`SendEnter`、`FetchHistory`、`Watch`、`Disconnect`、`SpawnUpload`、`CancelToken`、`PasteText` | 必须通过不可变 `TargetGuard` / `PasteGuard` / `HostGeneration` 校验，且仅命中白名单目标 |

3. **横向实体隔离（Frame Condition & Target Whitelist）**：每条命令都在多实体世界（同主机兄弟终端 `T2`、跨主机终端 `T3`、兄弟对话 `C2`/`C3`、兄弟主机 `H2`）中执行，操作前后对所有无关兄弟做全量快照比对（必须完全相等），同时校验所有 `Effect` 的目标 ID 严格落在白名单内。

### 测试分层与运行命令

| 测试层 | 文件 / 模块 | 覆盖内容 | 运行命令 |
| :--- | :--- | :--- | :--- |
| **1. Core 程序图行走与契约矩阵（毫秒级）** | [`core/src/contracts.rs`](../core/src/contracts.rs)、[`core/src/graph_walks.rs`](../core/src/graph_walks.rs) | 六大纯核状态矩阵 + 7 张声明式图 Tarjan `SCC=1` + 节点级 Store 权限 + 覆盖引导行走（合法/非法边全覆盖 + 未到点/到点虚拟时钟边界）+ 严格 1-minimal `ddmin` 缩减 | `cargo test --locked -p retty-core` |
| **2. Daemon 权威边界与黑盒 CLI 图行走（秒级）** | [`daemon/src/agents.rs`](../daemon/src/agents.rs)、[`daemon/src/hook.rs`](../daemon/src/hook.rs)、[`daemon/tests/contracts.rs`](../daemon/tests/contracts.rs) | `AgentRegistry` 5 节点图行走（含损坏 `agents.json` 零覆写故障边与 `ddmin`）、`PrefsStore` 并发落盘与坏文件免疫、`retty context --json` 黑盒 CLI 图行走、Outbox 路径穿越与 `retty verify` 探针隔离 | `cargo test --locked -p retty-daemon --lib agents::`、`hook::`；`cargo test --locked -p retty-daemon --test contracts` |
| **3. Shell、叠加模态与 UI 几何/空转底线（秒级）** | [`src/tests/contracts.rs`](../src/tests/contracts.rs)、[`src/tests/monkey.rs`](../src/tests/monkey.rs) | 单模态与叠加模态按键/粘贴零 PTY 泄漏、分屏拆组与关非焦点标签隔离、无头 UI 几何零重叠、静默帧零空转底线、`ddmin` UI 操作缩减 | `cargo test --locked -p retty --bin retty tests::contracts::`、`tests::monkey::` |
| **4. 五节点拓扑、Mermaid 零漂移与棘轮门禁（秒级）** | [`src/tests/topology_contracts.rs`](../src/tests/topology_contracts.rs)、[`scripts/coverage-ratchet.py`](../scripts/coverage-ratchet.py)、[`scripts/file-lines-ratchet.py`](../scripts/file-lines-ratchet.py) | `retty-core` 与 UI 纯度、DeskDB/DaemonDB 全量单写者与零厂商硬编码（三段式报错）；`docs/architecture.md` Mermaid 零漂移校验；核心目录单调覆盖率棘轮（拦截新增 0 覆盖文件）与大文件行数棘轮；夜间 `cargo-mutants` 变异抽检 | `cargo test --locked -p retty --bin retty topology_contracts::`、`python3 scripts/file-lines-ratchet.py --baseline .ci/file-lines-baseline.json --root .` |
| **5. 全量协议、算子模糊与真实接缝端到端** | `vt/`、`net/`、`fuzz/`、`daemon/tests/`、`scripts/test-*.sh\|py\|ps1` | VT/Net/Protocol 16/图形解析 `cargo-fuzz` + 真实尺度 10k 行滚回底线、Mesh 三节点无 SSH 路由、回环/弱网 OpenSSH、Xvfb 窗口/图形/Win32/macOS 接缝回归 | `cargo test --locked --workspace`、`scripts/test-ssh.sh` |

---

## 6. 扩展指南：新功能应该加在哪里？

开发新功能或重构前，先按此表确定唯一落点：

| 变更类型 | 唯一落点 | 禁止事项 | 必补测试 |
| :--- | :--- | :--- | :--- |
| **新用户操作 / 状态流转** | 在 `src/core/` 新增事件与纯 `step()` 分支；UI 层只派发意图并读派生视图 | 禁止在 UI 闭包或 `app.rs::poll()` 写事后修补或直调 I/O | Core 零 I/O 单测（断言状态 + 返回 `Effect`） |
| **新外部 I/O / 定时 / 传输能力** | Core 定义 `Effect` 与回传 `Event`；Shell 实现薄执行器并始终回传成功/失败 `Event` | 禁止在工作线程直接改业务状态，或吞掉错误不回传 | Core 成功/失败/乱序单测 + Shell 最小契约测试 |
| **新 Agent 协议或生命周期态** | 先更新 `daemon/src/protocol.rs` / `agents.rs` 与 `retty verify`，再扩展 `TerminalAttachment` 或只读元数据 | 禁止靠扫终端文本或进程名猜 Agent 状态；禁止绕过 `binding_id` | Daemon 验收测试 + Core 穷尽状态转移单测 |
| **新持久化文件** | 先登记到 **2.2 唯一写者矩阵**；Core 发不可变快照与保存 `Effect`，Shell 唯一写者原子替换 | 禁止多模块直写同一文件；禁止把可派生状态写入磁盘 | 原子写/损坏 `Blocked` 保护单测 |
| **纯视觉 / 高频终端渲染优化** | 仅改 `src/ui/`、`src/terminal.rs` 或 `vt/` | 禁止把高频像素、滚动偏移或 VT 网格塞入 Core | `vt/` 测试、Rune 无窗口或 `perf_render` 基准 |

### PR 自检红线

1. 是否新增了本可通过只读方法派生的可变字段？
2. 是否破坏了持久化「唯一写者」约束？
3. `src/core/` 是否仍保持零 I/O、零 `Instant::now()`、零线程？
4. 跨异步步骤的目标校验是否封装为不可变 `Guard` / `Generation`？
5. 外部失败、取消与乱序晚到事件是否都能在 Core 单测中零 sleep 复现？
6. 若调整了节点拓扑、持久化表或核心状态机，是否同步更新本文？
