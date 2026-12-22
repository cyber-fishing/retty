# 五节点架构、状态护栏与隐私

Retty 在工程上将**业务控制面**与**外部 I/O / 高频渲染数据面**彻底切开：复杂并发、异步重连、持久化守卫与协议租约收敛在零 I/O 纯核 crate `retty-core`，终端网格与 GPU 像素留在 Shell 数据面零拷贝渲染。

---

## 一、Workspace 分层与平台边界

| Crate / 目录 | 职责 | 关键约束与平台 |
| --- | --- | --- |
| `core/`（`retty-core`） | 7 大纯同步控制面状态机 + `harness` / `graphs` 图行走与 `ddmin` 缩减底座 | 全平台；**零 I/O、零线程、零墙钟（`Instant::now`/`SystemTime::now`）、零 UI/daemon 依赖** |
| `src/`（`retty`） | Rune 桌面客户端、Shell 适配器（执行 `Effect`）、草稿本、收发箱与自动更新 | macOS / Linux / Windows（Windows 仅本地 ConPTY + 普通 SSH） |
| `daemon/`（`retty-daemon`） | 协议 `16` 单机守护进程、`pty-holder`、`AgentRegistry`、`PrefsStore`、Notes/Outbox/Cache、`retty hook` 与 CLI | Unix（支持双架构静态 musl 嵌入桌面端） |
| `vt/`（`retty-vt`） | VT100/ANSI/OSC 解析器、软折行重排、DEC 2026/2027 | 全平台；零 UI 依赖 |
| `net/`（`retty-net`） | URL 识别与重写、按需端口转发、反向混合代理、Fake-IP DNS / 透明桥接、Mesh Relay | 全平台；**`#![forbid(unsafe_code)]`** |
| `net-helper/`（`retty-net-helper`） | 可选隔离 Linux cgroup v2 eBPF 透明网络辅助进程 | Linux（显式 `sudo retty-net-helper install`，`SO_PEERCRED` 鉴权） |

---

## 二、五节点边界与七大零 I/O 状态机

系统划分为 5 个职责单一的逻辑节点，跨节点仅传递不可变消息（Intent / Effect / Fact / Snapshot）：

1. **Rune UI 层（`src/ui/`）**：只做纯投影渲染并发出用户意图，严禁直接写盘、发 RPC、开线程或直写 PTY。
2. **Desktop Core（`retty-core`）**：纯函数 `step(event, now) -> Vec<Effect>`，包含 7 个正交核心状态机：
   - `AgentPadCore`：租约绑定、按 `(host, conversation)` 寻址、投递事务与 `TargetGuard` 延迟提交防串台；
   - `HostLifecycleCore`：单调 `HostGeneration` 代际管理，原地升级或切通道自动强制重启订阅；
   - `PasteUploadCore`：`PasteGuard` 版本栅栏守卫远端截图/文件上传与延迟插入；
   - `NotifyCore`：多源状态汇流、边沿去噪、`BEL` 防双响与非信任文本隔离；
   - `RecoveryCore`：`1/2/5/10/30/60s` 退避重连、休眠偏斜检测、认证失败熔断与 `probe_id` 校验；
   - `OverlayCore`：8 类重叠模态优先级与按键零 PTY 泄漏隔离；
   - `NetworkModeCore`：`Auto → eBPF / Env` 探活决策与驱动降级守护。
3. **Desktop Shell（`src/app.rs` / `manage.rs` / `hosts.rs` / `terminal.rs`）**：执行 Core 下发的 `Effect`，持有 `retty-vt` 与 GPU 数据面，把结果封装为不可变 `Event` 回送 Core。
4. **Retty Daemon（`daemon/`）**：单机权威管理 PTY 进程池、颁发校验 `binding_id` 与管理 `DaemonDB`。
5. **External Agent**：按 Trait 契约接入 `retty hook` 或标准 OSC，零本地绑定缓存。

---

## 三、单写者持久化与损坏免疫

每一份持久化文件在全系统内**只允许唯一一个写者**，统一通过「唯一临时文件 → `fsync` → 原子改名 → 父目录 `fsync`」落盘；读到损坏文件一律进入 `Blocked` 状态并保留原磁盘字节，**绝不静默以空状态覆写用户数据**：

| 持久化数据 | 位置 | 唯一写者 | 损坏处理 |
| --- | --- | --- | --- |
| `config.json` / `state.json` | Desktop 配置目录 | `src/storage.rs` | 切入临时工作区并告警，原文件原样保留 |
| `scratchpads/<sha256>.json` | Desktop 配置目录 | `src/scratchpad/archive.rs` | 标记 `ArchiveState::Blocked`，拒绝覆写；健康兄弟对话不受影响 |
| `inbox/<id>/receipt.json`、`sent.json` | Desktop 收发目录 | `src/inbox/disk.rs` / `changes.rs` | 收件校验字节数与 SHA-256；`sent.json` 损坏时标 `sent_blocked` |
| `agents.json`、`PREFS.md`、`notes`、`outbox` | 各机 `~/.retty/remote/` | `daemon/src/{agents,notes,transfer}.rs` | 全程锁内 `0600` 原子替换；损坏或超限时拒写原文件 |

---

## 四、机械门禁与测试护栏

Retty 采用 `graph-harness` 三级风险分级测试，在每次 CI 与夜间流水线中由机器强制执行：

- **纯核状态机与程序图行走**：7 张声明式小图均通过 Tarjan `SCC=1` 死胡同机检、节点级 Store 权限校验、`docs/architecture.md` Mermaid 零漂移校验，以及覆盖引导随机行走（90% 合法/故障边 + 10% 非法边全覆盖 + 虚拟时钟边界 + 严格 1-minimal `ddmin` 缩减）。
- **算子层模糊测试**：`fuzz/` 持续对 VT 解析、代理/Relay、协议 16 帧解码与内联图片解析执行 `cargo-fuzz`。
- **架构纯度与棘轮**：`topology_contracts.rs` 静态校验纯核零 I/O、UI 零副作用、单写者白名单与 Daemon 零厂商硬编码；CI 强制执行核心目录覆盖率单调棘轮（`coverage-ratchet.py`）与大文件行数棘轮（`file-lines-ratchet.py`）。
- **真实平台接缝测试**：Linux 隔离回环 OpenSSH + Xvfb 窗口/图形/TUI 套件、macOS 原生 AppKit 回归与 Windows 原生 Win32 `SendInput` + ConPTY 自动化测试。

---

## 五、配置目录、安全与隐私边界

配置目录默认位于 `$XDG_CONFIG_HOME/retty`（Linux / macOS，回退 `~/.config/retty`）或 `%LOCALAPPDATA%\Retty`（Windows），可通过环境变量 `RETTY_CONFIG_DIR` 覆盖：

- **零凭据托管**：SSH 认证始终完全交给系统 OpenSSH，Retty 不保存 SSH 密码或私钥口令。
- **明文配置提醒**：页面自定义环境变量与初始化命令以明文写入 `config.json`，请勿在其中填入密钥或 Token。
- **最小网络暴露**：`retty-daemon` 仅使用本机/远端用户私有 Unix socket；端口转发默认仅监听 `127.0.0.1`；离线收件永不自动打开或执行。
- **零遥测**：除用户显式开启的 GitHub Releases 更新检查外，Retty 不向任何第三方服务器上报使用数据。
