<p align="center">
  <img src="assets/icon.png" alt="Retty 图标" width="128" />
</p>

# Retty

> 面向本地与云服务器的原生终端工作区。

Retty 使用 Rust 与 [Rune](https://github.com/anomalyco/rune) 构建，兼顾原生桌面性能与持久化远程开发体验。通过 SSH 连接服务器时，Retty 会自动识别远端平台并部署或复用单文件静态 `retty-daemon`，无需预装 Rust、root 权限或 systemd 服务。

Linux 原生窗口示例：[在线文档站](https://cyber-fishing.github.io/retty/) · [轻提示与状态图标](docs/screenshots/toast.png) · [页面总览](docs/screenshots/pages.png) · [收发箱](docs/screenshots/transfers.png) · [路线图 Roadmap (#32)](https://github.com/cyber-fishing/retty/issues/32)

---

## 核心特性

- **关窗不掉线**：会话由本机或远端 `retty-daemon`（协议 `16`）托管，重连自动恢复 Shell、进程、目录、屏幕与滚回历史，不重放初始化命令与未提交输入。
- **零配置远端部署**：桌面端内置 Linux `x86_64` / `aarch64` 静态 musl daemon，首次连接按 SHA-256 校验上传并原子安装，后续代码变更按构建指纹自动无感升级。
- **机器 · 页面 · 分屏**：按机器与项目页面组织终端；任意已有标签可随时组合为平铺/左右/上下分屏，拆组不中断进程；`⌘ K` / `Ctrl Shift K` 总览全部页面快照。
- **Agent 草稿本（Scratchpad）**：运行中的终端可随时打开草稿本（Markdown / LaTeX / Mermaid / 本地图片），**同一轮对话内 AI 的多段连续输出自动合并到单条时间线步骤**，支持实时回复偏好（`PREFS.md`）与协议 16 跨终端对话恢复。
- **双向文件与剪贴板**：`⌘ V` / `Ctrl Shift V` 直接粘贴截图或文件到远端缓存并插入路径；收发箱支持离线排队、断点续传、SHA-256 校验与 `retty send` / `retty inbox` CLI。
- **按需端口转发与网络共享**：点击远程终端中的 `localhost` / OSC 8 链接自动建立或复用本地转发；支持按机器开关反向 SOCKS 共享本机网络。
- **现代终端协议**：支持 Kitty 键盘协议 / `modifyOtherKeys`（区分 `Shift+Enter` 与 `Enter`）、OSC 8 超链接、OSC 10/11/2031 主题查询、OSC 133 命令块、DEC 2026 同步刷新、DEC 2027 字素簇及 Kitty / iTerm2 / Sixel 内联图片。

---

## 下载与安装

### macOS（Homebrew 推荐 / 一键脚本）

```sh
# 方式一：Homebrew Cask（推荐，安装与升级一步到位，自动装好 Retty.app 与 retty CLI）
brew install --cask cyber-fishing/tap/retty
# 后续升级：brew upgrade --cask retty

# 方式二：零成本终端一键脚本（HTTPS + SHA-256 校验，免 Gatekeeper 弹窗）
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash
```

正式版可在 [GitHub Releases](https://github.com/cyber-fishing/retty/releases) 下载，开发期产物可在 [Desktop installers](https://github.com/cyber-fishing/retty/actions/workflows/desktop-packages.yml) Artifacts 获取。每个平台均附带安装包、便携包与 SHA-256 校验文件。

| 平台 | 架构 | 安装包 | 便携包 | 支持范围 |
| --- | --- | --- | --- | --- |
| macOS | Apple Silicon (`arm64`) / Intel (`x86_64`) | DMG | `tar.gz` | 完整功能（本机与远端托管、草稿本、收发箱、转发/共享） |
| Linux | `x86_64` / `arm64` | DEB | `tar.gz` | 完整功能（本机与远端托管、草稿本、收发箱、转发/共享） |
| Windows | `x86_64` | 当前用户 MSI | ZIP | 原生 ConPTY（PowerShell / `cmd.exe`）+ 系统 OpenSSH；托管 daemon、收发箱与反向共享仅限 Unix 桌面端 |

- **自动更新**：默认后台检查 GitHub Releases（可在「设置 → 行为」关闭或手动检查），下载前强制校验 SHA-256 摘要，并核对版本与签名。支持命令行 `retty --check-update` 与 `retty --update`。
- **签名说明**：macOS 构建默认采用本机临时签名（未公证）；Windows 安装包未做发布者签名。

---

## 常用快捷键

| 操作 | macOS | Linux / Windows |
| --- | --- | --- |
| 设置 | `⌘ ,` | `Ctrl ,` |
| 页面总览 | `⌘ K` | `Ctrl Shift K` |
| 新建页面 | `⌘ N` | `Ctrl Shift N` |
| 新建 / 关闭终端 | `⌘ T` / `⌘ W` | `Ctrl Shift T` / `W` |
| 切换标签 | `⌘ [` / `]` | `Ctrl Shift [` / `]` |
| 组合或调整分屏 | `⌘ D` | `Ctrl Shift D` |
| 切换窗格 / 调整分隔线 | `⌘ Shift 方向键` / `⌘ Shift ⌥ 方向键` | `Ctrl Shift 方向键` / `Ctrl Shift Alt 方向键` |
| 粘贴文本、截图或文件 | `⌘ V` | `Ctrl Shift V` |
| 查找历史 / 搜索收发箱 | `⌘ F` | `Ctrl Shift F` |
| 切换终端与草稿本 | `⌘ Shift E` | `Ctrl Shift E` |
| 发送并回车 / 仅插入终端 | `⌘ Enter` / `⌘ Shift Enter` | `Ctrl Enter` / `Ctrl Shift Enter` |
| 打开收发箱（Unix） | `⌘ Shift I` | `Ctrl Shift I` |
| 命令块导航 / 复制命令或输出（OSC 133） | `⌘ ↑/↓` · `⇧⌥⌘ C/O` | `Ctrl Alt ↑/↓` · `Ctrl Shift Alt C/O` |

---

## 服务器托管与自动化

在「设置 → 服务器」添加主机或从 `~/.ssh/config`（含 `Include`）批量导入别名，点击侧栏「机器」旁的 **+** 即可连接。

### Daemon 自动部署与无感升级

每次建立托管连接时，Retty 通过现有 SSH 连接检测远端架构与运行态，仅在构建指纹变化时上传内嵌的 `retty-daemon`（位于远端 `~/.retty/remote/`，私有 Unix socket，不开放公网端口、不修改 Shell 配置）：

| 远端状态 | Retty 行为 |
| --- | --- |
| 未安装或 socket 失效 | 上传匹配架构的静态 daemon，校验 SHA-256 后原子安装并启动 |
| 当前构建已在运行 | 直接复用，不重复上传 |
| 旧构建空闲（无活跃终端/传输） | 原子替换后平滑切换为新进程 |
| 协议 7–16 旧构建仍有活跃终端、传输空闲 | 立即切换主控核心进程；新标签用新版 PTY 进程，旧标签继续沿用原进程保留现场 |
| 协议不兼容且仍有活跃任务 | 保持原进程并提示，不强杀用户任务 |

- **断线重连**：意外断线按 `1 / 2 / 5 / 10 / 30 / 60s` 退避重挂原会话；主动断开、认证失败或主机密钥错误会停止重试。
- **只读观察**：在托管主机上执行 `retty sessions` 与 `retty observe <会话ID>` 可多端只读跟随画面，不发送输入也不改窗口尺寸。
- **网络转发与压缩**：新建 SSH 连接默认启用无损压缩（可用 `RETTY_SSH_COMPRESSION=0` 关闭）；托管模式将终端/文件通道与端口转发通道分离；点击远程 `http://localhost:PORT` 或 OSC 8 链接自动建立本地映射。

---

## Agent 草稿本与文件收发

### 终端与草稿本（Scratchpad）

Retty 默认以**纯终端模式**启动（不对任何 Agent 做适配、不注入回复偏好、也不会自动跳转到草稿本）。如需使用草稿本与 Agent 联动，请在 **设置 → Agent** 手动开启「启用 Agent 适配与草稿本」，之后即可在运行中的终端点击标签栏「草稿本」写作或按需启用自动打开。

- **发送前看目标**。未绑定 Agent 时，按钮显示「发送到终端」。发送会自动按回车，Shell 可能直接执行草稿。想先检查内容，选「仅插入」，回到终端后手动提交。
- **发送后看反馈**。Retty 先粘贴，复核会话和输入后再发回车。两次提示只表示终端输入进度。Agent 是否开始工作，需要看运行状态或实际回复。
- **长文与附件**。正文超过 2048 个 UTF-8 字节时会自动转为 Markdown 文件。终端不支持括号粘贴时，多行输入也会转为文件。终端收到的是文件路径。附件失败会保留整份草稿，请移除或重新添加失败项再发送。
- **读回复**。停在最新一轮时自动跟随。回看旧内容时，点「未读」可跳到最近的未读回复。按 Esc 返回终端，草稿留在原标签中。
- **跨终端恢复（协议 16）**：宿主提供稳定对话 ID 时，在同一主机用同一 Agent 恢复对话即可带回原草稿、历史、置顶与附件引用；否则草稿仅绑定当前终端标签。

### 双向文件收发箱

```sh
# Agent / 远端脚本发文件到桌面（离线自动排队，重连后校验 SHA-256 续传）
retty send ./report.pdf
retty send --json -- "实验结果 01.csv" ./chart.png

# Agent 查看桌面主动发来的文件（位于 ~/.retty/inbox/）
retty inbox --json
```

- 桌面发件支持在「工具 → 收发箱」选择机器与文件（优先 `rsync`，依次回退 `scp` 与 SSH 直传，单文件上限 4 GiB，不自动打开或执行收到的文件）。
- 剪贴板粘贴的图片与远端文件存放在独立缓存目录 `~/.retty/cache/`（上限 8 GiB，超过 24 小时自动清理）；普通多行粘贴保留浮动确认，防止误执行命令。

### 外部程序状态信号（OSC 7501）

支持 [OSC 7501](https://control-codes.page/osc/program-status/) 的程序可在标签、后台页面或收起的机器行展示工作/等待/出错/完成标记：

```sh
printf '\033]7501;state=blocked:kind=question\007'
printf '\033]7501;state=clear\007'
```

---

## 从源码构建与验证

前置依赖：较新的稳定版 Rust（全工作区固定 `Cargo.lock`，统一使用 `--locked`）；macOS 需 Xcode Command Line Tools；Linux 打 DEB 包需 `dpkg-dev` 与 `desktop-file-utils`；Windows 打 MSI 包需 Rust MSVC、Windows SDK 与 WiX 3。

```sh
# 构建立即可用的发布包并启动（macOS / Linux）
./run.sh

# 仅构建各平台安装包与校验文件
./scripts/build-macos.sh --dmg   # macOS .app + DMG + tar.gz
./scripts/build-linux.sh         # Linux DEB + tar.gz（内嵌双架构 musl daemon）
./scripts/build-windows.ps1      # Windows PowerShell 7: MSI + ZIP
```

### 常用检查与测试

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace

# 零 I/O 核心状态机单测（毫秒级）
cargo test --locked -p retty core::

# 隔离回环 OpenSSH 端到端套件（Linux）
scripts/test-ssh.sh

# 原生 Win32 桌面 SendInput + MoveWindow + ConPTY 测试（Windows PowerShell 7）
./scripts/test-windows-desktop.ps1
```

---

## 配置与隐私

配置目录默认位于 `$XDG_CONFIG_HOME/retty`（Linux/macOS，回退 `~/.config/retty`）或 `%LOCALAPPDATA%\Retty`（Windows），可通过 `RETTY_CONFIG_DIR` 覆盖：

- `config.json` / `state.json`：机器、页面、外观设置与标签/分屏运行态。
- `scratchpads/`：按 `(host, conversation)` 哈希分片保存的具名对话草稿归档。
- `inbox/` 与 `sent.json`：桌面收件副本、收据及最近 256 次发送记录。

SSH 认证始终交给系统 OpenSSH，Retty 不保存密码；环境变量与页面初始化命令以明文保存，请勿写入密钥或口令。

---

## 文档索引

- [在线文档站（中英双语）](https://cyber-fishing.github.io/retty/)：产品理念、安装与更新、工作区指南、远端托管、端口转发与 eBPF/Mesh、Agent 草稿本与架构总览
- [路线图 Roadmap (#32)](https://github.com/cyber-fishing/retty/issues/32)：通知、统一 Hook 与移动端 Companion、草稿本多媒体、多节点网络、日志与自定义快捷键演进规划
- [架构与状态约束](docs/architecture.md)：五节点边界、`src/core/` 零 I/O 状态机、唯一写者矩阵与扩展规范
- [产品设计](docs/design.md)：对象模型、交互细则与 Agent 接入协议
- [终端兼容性](docs/terminal-compatibility.md) · [内联图片兼容性](docs/graphics-compatibility.md) · [终端性能复测](docs/terminal-performance.md)
- [实现与验证](docs/progress.md) · [macOS 原生回归](docs/macos-testing.md)
- [Daemon 协议与生命周期](daemon/README.md) · [网络通道](net/README.md)
