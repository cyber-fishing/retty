# Retty 架构约束与状态收敛改造方案

本文以架构变更提案（对应 GitHub Issue [#31](https://github.com/cyber-fishing/retty/issues/31)）的形式，定义 Retty 的节点边界、网络拓扑、持久化写权限与状态分层规则，并说明对应的定向改造与新功能扩展落点。产品对象定义见[产品设计](design.md)，当前实现清单见[实现与验证](progress.md)。

---

## 1. 改造动机（Motivation）

随着多机托管、分屏、收发箱、Agent 协议 16（会话绑定）和延迟自动提交逐步叠加，当前桌面端的核心问题已经不是「功能做不出来」，而是**状态分散 + 副作用耦合导致的测试成本高与隐性竞态 Bug**。

### 1.1 当前最痛的 4 个工程问题

1. **测纯状态逻辑必须背着整套真实运行时**
   - [src/tests/scratchpad.rs](../src/tests/scratchpad.rs) 中为了验证两标签页切换、撤销关闭、切对话取消延迟提交，必须启动真实 `retty-daemon` 线程、Unix socket、真实 PTY、`thread::sleep` 轮询和 Rune 无窗口运行时。
   - 为了制造并发交错窗口，测试甚至被迫手工篡改内部字段（如 `pending_submits[0].fire_at = Some(1e6)`）；且在 `randomized_session_transitions_match_the_two_tab_model` 里已经不得不在测试侧手写一套独立状态机来对照真实现。
2. **同一事实维护了多份可变副本，靠「事后修补」维持一致**
   - [src/scratchpad/archive.rs](../src/scratchpad/archive.rs) 同时维护按 Tab 索引的 `pads`、按绑定索引的 `archive.bound`、`archive.parked`、`archive.temporary` 四张可变 Map，每次 `poll` 都要跑 `reconcile_conversations` 来回搬运草稿；同时 [src/app.rs](../src/app.rs) 的 `poll()` 里还要额外补一段循环去关闭「已撤销但 `pad.open` 仍为 true」的视图。
3. **跨异步步骤的目标守卫散落且重复**
   - 草稿投递保护分散在 [src/manage.rs](../src/manage.rs) 的 `deliver_scratchpad`、`finish_staged_injection`、`poll_pending_submits`（以及 `scratchpad.injecting`、`pending_submits`）中；剪贴板/拖拽远端上传又在 `src/app.rs`（`paste_rx` / `upload_jobs` / `deferred`）里写了一套相似的守卫逻辑。任何一处漏掉某个失效条件（焦点切换、输入变更、会话切换、`binding_id` 失效），就会导致误发回车或串台。
4. **连接与订阅状态缺少单一不可变代际**
   - [src/hosts.rs](../src/hosts.rs) 的 `Host` 拆成 8 个独立 `Mutex`/`Atomic` 字段（`connection`、`published`、`share`、`shared_port`、`connection_revision`、`syncing`、`logout_risk`、`warn_logout`），各自独立更新。
   - 结果之一是已知隐患：`Event::DaemonUpgraded` 升级远端 daemon 后没有触发 `scratchpad.watch` / `inbox.watch` 重连；如果桌面端早先连过旧协议（`< p15`），订阅线程会直接退出且不再恢复。

### 1.2 借鉴的核心原则（Crux 理念，不引入 Crux 框架）

我们借鉴 [redbadger/crux](https://github.com/redbadger/crux) 的架构纪律（Elm/TEA + Sans-IO：纯 Core 状态机产出显式 `Effect`，薄 Shell 执行 I/O 并回传不可变 `Event`），**但不引入 `crux_core` crate**——因为 Retty 是纯 Rust + Rune，没有跨 Swift/Kotlin/TS 的 FFI 序列化需求，且高频终端网格不能放进每次全量重建的 `ViewModel`。

全项目收敛为 4 条硬原则：

1. **不可变优先**：能用不可变事实（Fact Snapshot）或纯函数派生（Derived View）解释的行为，**绝不存成可变状态**。
2. **单一写者（Single Writer）**：每一份持久化数据在全系统里只允许**一个节点**拥有写权限，其他节点只能读快照或发写意图。
3. **状态转移与副作用分离**：业务状态转移必须同步、纯内存、零 I/O，只通过返回显式 `Effect` 请求外部动作（RPC、写盘、定时器、写 PTY）。
4. **区分控制面与数据面**：终端的 PTY 字节流、VT 网格、帧预算与渲染缓存留在 Shell（数据面）；Core 只持有终端控制面事实（存活、会话 ID、实例号、输入版本号、括号粘贴模式）。

---

## 2. 节点与网络关系：改造前 vs 改造后

### 2.1 改造前（现状）：状态、线程、磁盘与控制流交织

现状下，`AppState` 同时承担 UI 状态、业务状态机、跨模块协调器和副作用调度器；`Scratchpad`、`Hosts`、`Inbox` 各自私自起线程、持锁、碰盘并回写状态，`AppState::poll()` 必须按隐式先后顺序做多轮事后修补。

```mermaid
flowchart TB
  UI["Rune UI (view + on_key + 按钮回调直接 &mut AppState)"]

  subgraph App["Desktop 进程: AppState (100+ 字段混放)"]
    Manage["manage.rs (投递校验 / pending_submits / 直接调 session.paste & send)"]
    Poll["app.rs::poll() (拉取 6+ mpsc + 事后关视图补丁 + 轮询延迟提交)"]
    Pad["Scratchpad (pads + archive.bound/parked/temporary + 直接 spawn 历史/存盘线程 + 同步读盘)"]
    Hosts["Hosts (8 个独立 Mutex/Atomic + SSH 线程 + DaemonUpgraded 漏刷新订阅)"]
    Inbox["Inbox (收发状态 + 磁盘读写 + 传输线程混在一起)"]
    Term["TerminalSession (PTY/VT 网格 + input_version + 直接发字节)"]
  end

  subgraph Disk["Desktop 磁盘 (多模块直写)"]
    D1["config.json / state.json"]
    D2["scratchpads/*.json"]
    D3["inbox/ & sent.json"]
  end

  subgraph Remote["本地 / 远端机器"]
    Daemon["retty-daemon + pty-holder"]
    DaemonDisk["agents.json / PREFS.md / daemon.sock.notes / outbox"]
    Agent["第三方 Agent + retty-hook.sh"]
  end

  UI -- "直接改字段 / 触发 I/O" --> Manage
  UI -- "直接改字段" --> Pad
  Manage -- "直接写 PTY" --> Term
  Manage -. "跨模块查 8 个条件" .-> Pad
  Poll -- "事后修补 open 状态" --> Pad
  Poll -- "定时发回车" --> Term
  Pad -- "同步读盘 + 后台写盘" --> D2
  Pad <-- "直连 socket 订阅" --> Daemon
  Hosts <-- "SSH ControlMaster" --> Daemon
  Inbox -- "直写" --> D3
  Inbox <-- "直连 socket" --> Daemon
  Poll -- "触发保存" --> D1
  Daemon --> DaemonDisk
  Agent -- "CLI (register/capture/note/send)" --> Daemon
```

### 2.2 改造后（目标）：五节点清晰边界与单向数据流

改造后，整个系统收敛为 **5 个职责单一的逻辑节点**。跨节点只传递**不可变消息（Intent / Effect / Fact / Snapshot）**，彻底切断跨层直接修改与隐式副作用。

```mermaid
flowchart TB
  UI["1. Rune UI 层 (纯投影渲染 + 发出 UserIntent)"]
  Core["2. Desktop Core (纯同步状态机: Model + Event -> Effects)"]

  subgraph Shell["3. Desktop Shell (所有 I/O、定时器与渲染热路径)"]
    TermRT["TerminalRuntime (PTY / retty-vt / DrainBudget / 渲染数据面)"]
    HostRT["HostTransport (OpenSSH ControlMaster / Deploy / Route / Forward / Share)"]
    DaemonPort["DaemonClientPort (Notes / Agents / Outbox 订阅与 RPC)"]
    DiskIO["DiskAdapters (Storage / ArchiveWriter / InboxDisk)"]
    TimerRT["Timer & Uploader (延迟提交计时 / 远端草稿暂存)"]
  end

  DeskDB["Desktop 持久化存储 (config / state / scratchpads / inbox / sent)"]

  subgraph HostNet["网络与 IPC 边界 (本机 Unix Socket / SSH 转发隧道 / Mesh Relay)"]
    Daemon["4. Retty Daemon (每机权威状态机 + pty-holder 进程池)"]
    DaemonDB["Daemon 持久化存储 (agents.json / PREFS.md / daemon.sock.notes / outbox / cache)"]
  end

  Agent["5. External Agent + Hook CLI (不可信外部输入 + 本地 binding-*.json 缓存)"]

  UI -- "UserIntent (不可变)" --> Core
  Core -- "只读 State / View 投影" --> UI
  TermRT -. "只读屏幕句柄 (零拷贝渲染)" .-> UI

  Core -- "Effect 指令 (不可变)" --> Shell
  Shell -- "Fact Event (不可变)" --> Core

  DiskIO -- "唯一写者" --> DeskDB
  HostRT <-- "SSH ControlMaster / 独立 Forward & SOCKS 通道" --> Daemon
  DaemonPort <-- "Unix Socket / SSH 转发 Socket (协议 16)" --> Daemon
  TermRT <-- "PTY 帧流 / 输入字节" --> Daemon

  Daemon -- "唯一写者" --> DaemonDB
  Agent -- "CLI RPC (带 session_id + binding_id)" --> Daemon
```

### 2.3 五节点权限契约（「能做什么 / 禁止做什么」）

| 节点 | 允许做的事 | 严格禁止的事 |
| :--- | :--- | :--- |
| **1. Rune UI** | 读取 Core 状态与只读派生视图；直接读取 `TerminalRuntime` 画面句柄渲染；把用户操作编码为 `UserIntent`；维护纯视觉临时态（弹簧、hover 像素、IME 组合态） | 禁止直接写磁盘、发 RPC、spawn 线程；禁止直接向 PTY 写字节；禁止把业务判断藏在按钮回调闭包里 |
| **2. Desktop Core** | 纯同步执行 `step(event, now) -> Vec<Effect>`；维护权威内存模型（Workspace、Host 代际、Agent 租约、对话工作区、投递事务、Inbox 相位）；提供纯函数派生查询 | 禁止任何 I/O（`std::fs`、socket、SSH、线程）；禁止调用系统墙钟 `Instant::now()` / `SystemTime::now()`（时间由 `now` 参数注入）；禁止持有终端 VT 网格或 GPU 图片缓存 |
| **3. Desktop Shell** | 执行 Core 下发的 `Effect`（SSH、Daemon RPC、订阅、写盘、上传、定时器、向 PTY 粘贴/发送字节）；管理 `retty-vt` 与 `DrainBudget`；把执行结果包装为不可变 `Fact Event` 回送 Core | 禁止自行修改业务状态（如擅自关闭草稿本、擅自决定取消投递或重试策略）；禁止绕过 Core 直接联动其他子系统 |
| **4. Retty Daemon** | 单机权威管理 PTY 生命周期（`pty-holder`）、`AgentRegistry`（颁发 `binding_id` 与防串台校验）、`Notes` 窗口与历史分页、`PREFS.md`、`outbox`/`cache`、Mesh 转发 | 不做桌面 UI 偏好决策；不信任客户端自选的 `binding_id`；不修改第三方 Agent 配置文件 |
| **5. External Agent / Hook** | 按协议 16 调用 `retty` CLI（`register --ensure`、`capture`、`note`、`send`、`inbox`、`agents --delete`）；在宿主私有目录缓存 `binding-*.json` | 禁止复用其他 PTY 或对话的 `binding_id`；禁止在接管失效后去掉 `--binding-id` 降级重试；禁止子代理覆盖主对话绑定 |

### 2.4 持久化存储「唯一写者」矩阵

| 持久化存储 | 所在位置 | 唯一写者 | 语义与约束 |
| :--- | :--- | :--- | :--- |
| `config.json` / `state.json` | Desktop 配置目录 | Shell `Storage`（[src/storage.rs](../src/storage.rs)） | Core 变更后发 `Effect::PersistWorkspace(snapshot)`，后台合并原子替换 |
| `scratchpads/<sha256>.json` | Desktop 配置目录 | Shell `ArchiveWriter`（[src/scratchpad/archive.rs](../src/scratchpad/archive.rs)） | 按 `(host, conversation_key)` 独立落盘；匿名 PTY 永不落盘；加载损坏时标记 `Blocked` 防止空稿覆盖 |
| `inbox/<id>/receipt.json`、`sent.json` | Desktop 收发目录 | Shell `InboxDisk`（[src/inbox/disk.rs](../src/inbox/disk.rs) / [changes.rs](../src/inbox/changes.rs)） | 仅响应 Core 下发的文件收发 Effect；不自动执行或预览收到文件 |
| `agents.json`、`PREFS.md`、`daemon.sock.notes/`、`outbox`、`cache` | 各机器 Daemon 目录 | `retty-daemon`（[daemon/src/agents.rs](../daemon/src/agents.rs) / [notes.rs](../daemon/src/notes.rs) / [transfer.rs](../daemon/src/transfer.rs)） | 桌面端只能经由 RPC 读写与订阅快照，严禁直接读写文件 |
| `retty-bindings/binding-*.json` | 宿主状态目录（`0600`） | 外部 Hook 脚本 | 仅为宿主侧凭证缓存；权威状态以 Daemon `agents.json` 为准 |

### 2.5 状态四分类红线

所有字段必须归入下列四类之一；**优先向更靠前的层级化简**：

| 优先级 | 状态类型 | 定义 | Retty 示例 | 约束 |
| :---: | :--- | :--- | :--- | :--- |
| 1 | **不可变事实（Immutable Fact）** | 外部产生的快照或一次性令牌 | Daemon 推送的 `AgentProfile`、`Note`、`Transfer`、`HostGeneration`、`TargetGuard` | 生成后永不就地修改，只整体替换或丢弃 |
| 2 | **纯派生视图（Derived View）** | 由权威状态纯函数计算得到 | `SessionScope`、`scratchpad_available`、`registered_scope`、合并后的 `Timeline`、未读角标、期望订阅集合 | **严禁存成可变字段或手动同步副本** |
| 3 | **持久化权威状态（Persistent）** | 需要跨重启保留的业务状态 | `AppConfig`、`RuntimeState`、`ConversationPad`、收发记录、Daemon 注册表与 Notes | 仅由唯一写者经原子替换落盘 |
| 4 | **局部临时可变状态（Ephemeral）** | 为性能或视觉服务的局部状态 | `retty-vt` 网格、`DrainBudget`、光标弹簧、`image_cache`、拖拽/悬停坐标、IME 组合态 | 严格禁闭在 Shell/UI 局部，**绝不反向驱动业务决策** |

---

## 3. 定向修改方案（Targeted Modifications）

本次改造**不做推倒重写**，而是围绕最高 Bug 密度的 4 个切口做定向收敛。改造优先级遵循「80% 精力解决 80% 问题」，从 Agent/Scratchpad 试点切入。

### 3.1 改造项总览

| 编号 | 优先级 | 涉及模块 | 现状问题 | 定向改造动作 | 消除的冗余可变状态 |
| :---: | :---: | :--- | :--- | :--- | :--- |
| **M1** | **P0** | [src/scratchpad.rs](../src/scratchpad.rs)、[src/scratchpad/archive.rs](../src/scratchpad/archive.rs) | 4 张 Map 来回搬运草稿 + 同步读盘 + `poll()` 事后关视图 | 对话草稿直接以 `PadKey = (HostId, ConversationKey)` 为主键存储；匿名草稿用 `PadKey::Pty(TerminalId)`；归档读写改为 `Effect::LoadPad` / `Effect::SavePad`；视图可用性完全由当前绑定派生 | 删除 `archive.bound`、`archive.parked`、`archive.temporary`、`reconcile_conversations` 及 `app.rs` 的事后关视图补丁 |
| **M2** | **P0** | [src/manage.rs](../src/manage.rs)、[src/scratchpad.rs](../src/scratchpad.rs)、[src/app.rs](../src/app.rs) | 无统一 Agent 租约模型；投递校验在 3 个函数里重复手写 | 在 Core 引入 **`TerminalAttachment`**（租约）+ **`DeliveryTransaction`** + 不可变 **`TargetGuard`**；把远端上传与延迟提交统一收进单一状态机 | 删除 `scratchpad.injecting`、散落的 `pending_submits` 轮询校验与 `finish_staged_injection` 重复判断 |
| **M3** | **P1** | [src/hosts.rs](../src/hosts.rs) | `Host` 拆成 8 个独立锁/原子字段；`DaemonUpgraded` 漏重建订阅 | 引入不可变 **`HostGeneration`** 快照（含 `generation_id`、`socket`、`protocol`、`capabilities`）；订阅层按当前 `HostGeneration` 派生目标订阅集，代际号变化自动发 `Effect::RestartWatch` | 收拢分散的 `published`/`connection_revision`/订阅状态不一致隐患，根治升级后丢注册推送 Bug |
| **M4** | **P1** | [src/app.rs](../src/app.rs)、[src/main.rs](../src/main.rs) | `AppState::poll()` 混杂状态迁移、业务修补与 I/O 执行 | 把核心状态机抽为纯模块（`src/core/`，零 I/O）；`AppState` 退化为 Shell 协调壳：收集外部通道事件 → 调用 `core.step(event, clock)` → 执行返回的 `Vec<Effect>` | 切断 UI/Poll 直接触发 I/O 与跨模块隐式联动 |

### 3.2 核心新增抽象：如何定义 Agent（M1 + M2 详解）

在 Core 里**不建模第三方 Agent 进程本身**（Retty 无法观测它是否卡死、思考中、还是停在空提示符），而是把 Agent 拆成两个正交状态机：

#### (A) 终端上的 Agent 租约状态机（`TerminalAttachment`）

每个托管终端只持有一个由 Daemon 快照驱动的封闭枚举；名称/版本/自检点颜色（`AgentMeta` / `AgentHealth`）只影响展示，不参与业务分支：

```mermaid
stateDiagram-v2
  [*] --> Unbound
  Unbound --> PtyOnly: AgentsSnapshot (有 session_id, 无 conversation_key, fail==0)
  Unbound --> Conversation: AgentsSnapshot (有 session_id + conversation_key + binding_id, fail==0)
  PtyOnly --> Conversation: AgentsSnapshot (升级为具名对话)
  Conversation --> Conversation: AgentsSnapshot (切换对话或 binding_id 变更 -> 取消旧事务 + LoadPad + FetchHistory)
  PtyOnly --> Unbound: 撤销 / fail>0 / 终端退出 / 订阅断开
  Conversation --> Unbound: 撤销 / 被新 PTY 接管 / fail>0 / 终端退出 / 订阅断开
```

约束效果：
- `agy` 启动后、发第一条消息前没有 `AgentsSnapshot` 覆盖该 PTY，模型中明确处于 `Unbound`，行为与现实完全一致。
- Tab 是否展示草稿本切换按钮（`scratchpad_available`）变为纯派生：`matches!(attachment, PtyOnly | Conversation) && terminal.alive`。
- 「切换对话」或「新 PTY 接管原对话（A → B → A）」不再搬运任何 Map，只需切换当前 Tab 指向的 `PadKey`，并由新旧 `binding_id` 差异自动产出 `Effect::SavePad`、`Effect::FetchHistory { binding_id }` 与 `Effect::CancelDelivery`。

#### (B) 投递与延迟提交事务状态机（`DeliveryTransaction` + `TargetGuard`）

把所有防误发、防串台守卫封装成一个**不可变值对象**：

```text
TargetGuard (不可变) = {
    terminal_id,
    session_instance,
    input_version,
    writer_id,       // Conversation 用 binding_id，PtyOnly 用 agent_id
    payload_hash,
}
```

状态转移图：

```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> StagingRemote: Deliver (需远端暂存) -> StageRemoteDraft
  Idle --> AwaitingEnter: Deliver (本地直贴 + auto_submit) -> PasteToPty + StartTimer
  Idle --> Idle: Deliver (仅插入) -> PasteToPty + ClosePad

  StagingRemote --> AwaitingEnter: DraftStaged(Ok) 且 guard 匹配 (auto_submit) -> PasteToPty + StartTimer
  StagingRemote --> Idle: DraftStaged(Ok) 且 guard 匹配 (仅插入) -> PasteToPty + ClosePad
  StagingRemote --> Idle: guard 失效或 DraftStaged(Err) -> CancelUpload + Warn

  AwaitingEnter --> Idle: TimerFired 且 guard 匹配 -> SendEnter
  AwaitingEnter --> Idle: guard 失效 (输入变更 / 退出 / 撤销 / 切换对话) -> CancelTimer
```

约束效果：
- 原来分散在 3 处、8 个条件里的防误发校验，收敛为一条不可变等式 `current_guard(tx.terminal) == Some(tx.guard)`。
- 后续剪贴板/拖拽远端粘贴（`paste_rx` / `upload_jobs`）可直接复用同一套 `TargetGuard` 机制。

### 3.3 测试策略变化（如何降低测试成本）

| 测试层 | 占比目标 | 运行方式 | 验证内容 |
| :--- | :---: | :--- | :--- |
| **Core 纯状态机测试**（新增主力） | ~80% | 零 I/O、零线程、零 sleep、虚拟时钟 `now: f64`；毫秒级跑上万步随机/属性测试 | Agent 绑定/接管/撤销、多 Tab 隔离、对话草稿归档指令、`TargetGuard` 全部竞态窗口、`HostGeneration` 升级后是否必发 `RestartWatch` |
| **Daemon 协议与验收测试**（保留） | ~10% | `daemon/tests/acceptance.rs`、`retty verify --json` | `binding_id` 颁发与越权拦截、Hook 脚本协议、Notes 分页、文件校验 |
| **薄端到端与原生层测试**（保留） | ~10% | `scripts/test-ssh.sh`、`scripts/test-keys.py`、多行听写/IME 回归测试、少量 Rune 布局/渲染冒烟 | 真实 OpenSSH 复用与部署、PTY 字节与括号粘贴、IME、真实窗口按键 |

---

## 4. 扩展指南：后续新增功能加在哪里？

以后任何新功能开发前，先按下方决策表确定唯一落点，再动手写代码：

| 新增功能类型 | 应该改哪里（唯一落点） | 严禁做什么 | 必须补的测试 |
| :--- | :--- | :--- | :--- |
| **新的用户操作 / 业务规则**（如草稿本新模式、快捷键策略、新状态流转） | 1. 在 **Core** 加 `UserIntent` 变体与纯 `step()` 分支<br>2. 在 **UI** 只发该 `UserIntent` 并读取派生视图 | 禁止在 UI 按钮回调或 `app.rs::poll()` 里直接写状态修补或调 I/O | Core 纯内存单测（断言状态 + 返回的 `Effect`） |
| **新的外部 I/O / 系统能力**（如新远端传输方式、新定时任务、新外部通知） | 1. 在 **Core** 定义新的 `Effect` 与对应的 `Fact Event`<br>2. 在 **Shell** 新增一个独立执行器实现该 `Effect` 并回传 `Fact` | 禁止在执行器线程里直接修改 Core 状态，或吞掉失败不回传 `Fact` | Core 测「发出正确 Effect + 处理成功/失败/乱序 Fact」；Shell 补最小契约测试 |
| **新的 Agent 能力或生命周期状态**（如支持「预注册 `Prebound`」、新程序状态信号、新 Hook 事件） | 1. 先更新 **Daemon 协议**（`protocol.rs` / `agents.rs`）与 `retty verify`<br>2. 在 **Core** 显式扩展 `TerminalAttachment` 枚举变体或只读 `AgentMeta`<br>3. 在 **Shell `DaemonClientPort`** 做无状态透传 | 禁止在桌面端靠猜测终端文本或进程名推断 Agent 状态；禁止绕过 `binding_id` 写入具名对话 | Daemon 验收测试 + Core 枚举穷尽状态转移测试 |
| **新的持久化数据** | 1. 先在本文 **2.4 唯一写者矩阵** 登记文件与唯一写者<br>2. Core 通过不可变 Snapshot + `Effect::Save*` 触发<br>3. Shell 写者原子替换落盘并在加载失败时回传 `Blocked` Fact | 禁止多个模块直写同一文件；禁止把可派生字段存进磁盘 | 原子写/损坏保护单测 + Core 加载/保存 Effect 测试 |
| **纯视觉 / 高频交互优化**（如新动画、新渲染高亮、新 VT 转义序列） | 仅改 **UI** / **Shell `TerminalRuntime`** / **`retty-vt`** | 禁止把高频渲染/滚动/像素数据倒灌进 Core 的业务状态或 `ViewModel` | `vt/` 兼容与 fuzz 测试、或 `perf_render` / Rune 无窗口视觉回归 |

### 新功能与重构 PR 自检清单（6 条红线）

1. **是否新增了本可派生的可变字段？**（能从权威状态算出来的，一律写成只读方法。）
2. **是否破坏了持久化唯一写者？**（是否有第二个模块直接调用了 `fs::write` / `write_json`？）
3. **Core 模块是否保持零 I/O、零 `Instant::now()`、零 `std::thread::spawn`？**
4. **跨异步步骤的目标校验是否封装进了不可变 Guard/Generation，而不是散落在 `if` 链里？**
5. **所有外部异步失败、取消、晚到乱序事件是否都能在 Core 单测里零 sleep 复现？**
6. **若涉及架构节点、持久化存储或核心状态机变化，是否同步更新了本文图表？**

---

## 5. 实施阶段与验收标准

1. **Phase 1（P0 试点：M1 + M2）**
   - 建立零 I/O 的 `src/core/` 模块，先落地 `TerminalAttachment`、`ConversationWorkspace`、`DeliveryTransaction` + `TargetGuard`。
   - 将 [src/scratchpad.rs](../src/scratchpad.rs)、[src/scratchpad/archive.rs](../src/scratchpad/archive.rs)、[src/manage.rs](../src/manage.rs) 中对应的状态搬运与守卫迁入 Core，保留原 Shell 线程作为薄执行器。
   - 验收：核心竞态与随机状态机测试在 Core 层纯内存毫秒级通过；原有 `daemon/tests/acceptance.rs`、`tests/scratchpad.rs`、`scripts/test-keys.py` 全部保持绿灯。
2. **Phase 2（P1：M3 + M4）**
   - 为 [src/hosts.rs](../src/hosts.rs) 引入不可变 `HostGeneration` 快照，按代际驱动 `scratchpad.watch` / `inbox.watch`，根治 `DaemonUpgraded` 订阅漏刷新问题，并补齐纯内存回归测试。
   - 将剪贴板/拖拽远端粘贴守卫统一复用到 `TargetGuard`，进一步压缩 [src/app.rs](../src/app.rs) `poll()` 里的手写状态修补逻辑。
3. **Phase 3（按需扩展）**
   - 评估 Phase 1–2 的测试收益后，再决定是否把 `Workspace`（页面/标签/分屏）与 `Inbox` 状态机也迁入同一 `src/core/` 模式。
