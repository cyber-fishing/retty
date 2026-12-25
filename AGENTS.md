# AGENTS.md

本项目采用 **graph-harness** 工程边界与测试原则（配合 [架构与状态约束](docs/architecture.md) 与 [产品设计](docs/design.md)）。本文件只列地图与红线，不抄写业务实现。

## 一、Workspace 地图

- `core/`（`retty-core`）：纯同步、零 I/O、零墙钟、零 UI 依赖的控制面状态机（`AgentPadCore` / `HostLifecycleCore` / `PasteUploadCore` / `NotifyCore` / `RecoveryCore` / `OverlayCore` / `NetworkModeCore`），以及 `harness` / `graphs` 验证底座。
- `src/`（`retty`）：Rune 桌面 UI 与 Desktop Shell 适配器（执行 `retty-core` 返回的 `Effect`，持有 `retty-vt` 与 GPU 渲染数据面）。
- `daemon/`（`retty-daemon`）：协议 16 单机守护进程、`pty-holder`、`AgentRegistry`、`PrefsStore`、Notes/Outbox/Cache、`retty hook` 公共生命周期运行时与 CLI。
- `vt/`（`retty-vt`）：零 UI 依赖 VT100/ANSI/OSC 解析器与软折行重排（算子层）。
- `net/`（`retty-net`）：`#![forbid(unsafe_code)]` 端口转发、反向混合代理共享、Fake-IP DNS / 透明桥接与 Mesh Relay（算子层）。
- `net-helper/`（`retty-net-helper`）：可选、独立隔离的 Linux cgroup v2 eBPF 透明网络辅助进程（仅由用户显式 `sudo retty-net-helper install` 安装，`SO_PEERCRED` 鉴权，不修改全局 `iptables` / `/etc/resolv.conf`）。
- `fuzz/`：`cargo-fuzz` 持续模糊测试目标（VT 解析、代理/Relay、协议 16 帧解码与内联图形解析）。
- `scripts/`：跨平台构建/打包、隔离回环 SSH / Xvfb / Win32 / macOS 接缝测试，以及单调覆盖率与大文件行数棘轮脚本。

## 二、三条架构红线（其余代码保持自由表达）

1. **先切开不变量与可变量，守住 `retty-core` 纯核边界**
   - 复杂并发/异步/持久化状态流转放进 `core/src/`，严禁磁盘、网络、线程、系统墙钟（`Instant::now` / `SystemTime::now`）或 `rune` / `retty-daemon` 依赖；外部时间与事件显式传入，核心只返回纯 `Effect`。
   - 派生状态一律现场计算，不存第二份可变副本。
2. **高危核心显式状态、版本栅栏、单写者与损坏免疫**
   - 异步/定时回调必带不可变版本栅栏（`TargetGuard` / `PasteGuard` / `HostGeneration` / `probe_id` / `binding_id`），过期回调静默丢弃。
   - 持久文件（DeskDB：`config.json`/`state.json`/`scratchpads/`/`sent.json`/`receipt.json`；DaemonDB：`agents.json`/`PREFS.md`/`note.json`/`transfer.json`）只允许唯一写者通过「唯一临时文件 → `fsync` → 原子改名 → 父目录 `fsync`」写入；读到损坏文件必须进入 `Blocked` 拒绝静默覆写原字节。
   - 零厂商硬编码：严禁在 `daemon/src/` 硬编码第三方 Agent 私有环境变量、路径或 transcript 启发式规则，严禁修改第三方 Agent 私有配置。
3. **机械门禁与防 AI「同源共谋」人审红线**
   - 架构纯度、单写者、Mermaid 零漂移、覆盖率棘轮（含拦截核心目录新增 0 覆盖文件）和大文件行数棘轮全部由测试与 CI 机械守护。
   - AI 可自由重构业务实现，但以下 **4 类改动必须明确告知人类并获批准（禁止静默修改凑绿灯）**：
     1. 修改声明式程序图拓扑（`core/src/graphs.rs` 或 Daemon 图定义）；
     2. 放宽 `observe()` 状态投影；
     3. 下调 `.ci/coverage-baseline.json` 或 `.ci/file-lines-baseline.json` 基线；
     4. 删除或弱化契约/不变量断言（`core/src/contracts.rs`、`core/src/graph_walks.rs`、`src/tests/topology_contracts.rs`、`daemon/tests/contracts.rs`）。

## 三、三级风险分级与接缝层（不要过度设计）

- **普通层（~70%，UI 样式/弹簧动画/排版/薄胶水）**：守住 `src/ui/` 不直接写盘或发 RPC，**不画状态图**。
- **算子层（~15%，`vt/`、`net/`、协议 16 编解码、图形/Markdown 提取）**：用差分预言机（整包 vs 随机切片）+ `cargo-fuzz` + 测试期缩容参数 + 少量真实尺度容量/性能底线测试，**不硬画状态图**。
- **高危核心层（~15%，`core/src/`、`daemon/src/{agents,hook}.rs`）**：声明式 3–6 节点正交小图（Tarjan `SCC=1` + 节点级 Store 权限 + Mermaid 零漂移）+ 覆盖引导随机行走（90% 合法/故障边 + 10% 非法边，合法边与非法边全覆盖，虚拟时钟测未到点与到点边界）+ 兄弟零串扰 + 严格 1-minimal `ddmin` 缩减 + 核心覆盖率棘轮 + 定期 `cargo-mutants` 变异抽检。
- **接缝层（Seam：OpenSSH / X11 / IME / Win32 ConPTY / macOS AppKit / 弱网限速）**：由 `scripts/test-*.{sh,py,ps1}` 单独兜底，不指望纯核全包。

## 四、验证命令

```sh
# 0. 本地与日常 CI 统一入口（格式化 / 脚本单测 / 行数棘轮 / Skill 版本一致 / Clippy / musl / 全工作区测试）
./scripts/check.sh

# 1. 格式与 Lint
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# 2. 纯核状态机、程序图行走、SCC=1 与 ddmin 回归（亚秒级）
cargo test --locked -p retty-core

# 3. 全工作区单测、五节点拓扑与 Mermaid 零漂移门禁
cargo test --workspace --locked -- --test-threads=1

# 4. 静态 musl daemon 与 net-helper 交叉检查
cargo check -p retty-daemon -p retty-net-helper --locked --target x86_64-unknown-linux-musl

# 5. 棘轮脚本自测、大文件行数棘轮与 Skill/版本一致性门禁
python3 -I -m unittest discover -s scripts -p 'test_*.py' -v
python3 -I scripts/file-lines-ratchet.py --baseline .ci/file-lines-baseline.json --root .
python3 -I scripts/check_skill_version.py --cargo-check-cli

# 6. 核心目录覆盖率单调棘轮（由 nightly.yml 执行，需 cargo-llvm-cov）
# cargo llvm-cov --workspace --locked --json --output-path target/coverage.json -- --test-threads=1
# python3 scripts/coverage-ratchet.py --baseline .ci/coverage-baseline.json --report target/coverage.json --root .
```
