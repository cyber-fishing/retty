<p align="center">
  <img src="assets/icon.svg" alt="Retty 图标" width="128" />
</p>

# Retty

> 面向本地与云服务器的原生终端工作区。

Retty 用 Rust 和 Rune 构建，把终端、SSH 会话、分屏、网络通道和文件收件放在同一个桌面窗口中。连接服务器后，Retty 会自行识别系统与 CPU 架构，检查 daemon 状态，并完成上传、安装、启动或更新；不需要在服务器上预装 Retty、Rust 或 systemd 服务。

## 能做什么

- **持续会话**：关闭窗口或断开网络后，托管终端仍由服务器上的 daemon 保管；再次连接可挂回原 Shell、进程、环境和终端画面。
- **自动部署**：按服务器实际状态复用、安装或升级 daemon，根据 `uname` 的结果选择对应系统与架构的安装包。
- **终端工作区**：用工作页整理项目，组合多个现有标签进行平铺、左右或上下分屏，拖动分隔线调整比例。
- **服务器管理**：导入 `~/.ssh/config` 中的 Host，或批量粘贴 SSH 地址；保留 OpenSSH 的账号、密钥、跳板机和主机配置。
- **Agent 文件收件**：在服务器执行 `retty send`，将报告、图片、日志或构建产物送入桌面收件箱；支持离线排队、断点续传和 SHA-256 校验。
- **网络通道**：按需打开远程 localhost 链接，或通过反向 SOCKS 将本机网络共享给新终端。
- **原生体验**：中英文界面、主题与字体设置、快捷键、搜索、多行粘贴确认，以及 macOS / Linux 状态栏菜单。

## 运行

### 发布包

解压发布包后运行 `./retty`。建议完整保留包内文件，以便使用 `retty-daemon` 命令和检查随附载荷。

Linux x86_64 与 ARM64 服务端程序也已直接内嵌到 `retty` 中：即使单独复制主程序，连接空服务器时仍能自动上传、安装和启动，不再依赖旁边是否存在 `daemons/` 目录。

### 从源码运行

需要较新的稳定版 Rust：

```sh
cargo build --workspace --locked
cargo run --locked -p retty
```

项目固定了 Rune 及相关 Cargo 补丁的 Git 修订版本，请保留 `--locked` 构建。开发模式会在可执行文件附近的 `daemons/` 之外，继续查找 `target/release/daemons/`；构建脚本也会把已有的 Linux release 载荷内嵌进桌面程序。`scripts/bundle.sh` 会先构建两个 Linux 服务端，再构建桌面端，保证发行程序内嵌的是本次构建的载荷。

## 连接服务器

在「设置 → 服务器」中添加一台服务器，或选择「导入服务器」：

- 导入 `~/.ssh/config` 及其 `Include` 中的具体 Host 别名。
- 粘贴 `dev@host:2222`、`ssh -p 2222 dev@host`、`ssh://dev@host:22` 等地址。
- 未连接的服务器只显示一行，点击该行或其工作页才开始连接；仅展开列表或搜索服务器不会发起 SSH。连接后才会在设备下展开工作页。

新服务器默认开启「保持会话并接收文件」。关闭此选项则使用普通 SSH，终端随本地窗口退出。

### daemon 自动化

Retty 在每次建立托管连接时完成协调，而不是只在首次连接时安装：

1. 通过 SSH 检测服务器的操作系统、CPU 架构和用户主目录。
2. 建立 Unix socket 转发，读取正在运行的 daemon 的构建与协议状态。
3. 从本机载荷中选择 `retty-daemon-<系统>-<架构>`。
4. 比较 SHA-256；只有内容变化时才上传。
5. 在服务器校验摘要和 `--version`，再通过临时文件原子替换程序。
6. 启动、升级或复用 daemon，验证协议后才开放终端和收件通道。

| 服务器状态 | Retty 的行为 |
| --- | --- |
| 没有 daemon、socket 失效或程序尚未安装 | 上传匹配架构的程序，安装并启动 |
| 当前构建已经运行 | 复用进程；程序内容一致时不重复上传 |
| 旧构建仍在运行，但没有活跃终端或文件传输 | 安装新程序，安全停止旧进程并启动新版本 |
| 兼容的旧构建仍有活跃工作 | 原子更新磁盘程序，保留旧进程和会话；待工作结束后的后续连接自动完成切换 |
| 本地没有匹配载荷，但服务器已有兼容 daemon | 直接复用现有服务，不误报为必须重新安装 |
| 协议不兼容且仍有活跃工作 | 保持原进程并报告错误，不强制结束用户任务 |

每个 daemon 都有源码和依赖锁文件生成的构建指纹。因此，即使包版本号与协议号没有变化，代码更新也能被识别并自动升级。

远端文件位于 `~/.retty/remote/`：主程序为 `daemon`，`bin/retty` 与 `bin/retty-daemon` 是入口链接，服务只监听用户私有的 `daemon.sock`。无需 sudo，不开放公网端口，不修改 Shell 配置文件。

#### 服务端平台与要求

| 服务器 | 架构 | 载荷 |
| --- | --- | --- |
| Linux | x86_64 | `retty-daemon-linux-x86_64`，静态 musl 构建 |
| Linux | ARM64 / aarch64 | `retty-daemon-linux-aarch64`，静态 musl 构建 |
| macOS | Intel / Apple Silicon | 对应平台的原生构建 |

发布脚本默认生成并内嵌两个 Linux 静态 daemon，同时保留当前桌面平台的原生 daemon。其他 macOS 服务端载荷需要在相应平台构建后放入 `daemons/`。Retty 也会依次检查 `RETTY_DAEMON_DIR` 和配置目录下的 `daemons/`；请只使用可信构建。

托管模式需要可免交互登录的 OpenSSH、Unix socket 转发，以及可写、可执行的用户主目录。服务器需提供 `sh`、`uname`、`mktemp` 和 `sha256sum` 或 `shasum`。首次主机确认、密码登录或环境不受支持时，可以使用「普通 SSH」完成交互登录后重试。Retty 不保存 SSH 密码。

### 会话与网络

- 「断开并保留会话」只收回本地连接，远端进程继续运行。
- 重新挂接不会重复执行工作页初始化命令，也不会重放未确认的输入。
- 如果服务器或 daemon 重启导致会话消失，Retty 会根据工作页定义重建终端并明确提示。
- 「共享本机网络」默认关闭；开启后，新终端通过反向 SOCKS 获得代理环境变量。
- 按住 Ctrl（macOS 为 ⌘）点击远程 HTTP(S) 地址，可自动创建本机回环端口转发并打开浏览器。

## 工作区与分屏

- 双击工作页名称可改名；工作页可设置默认目录、环境变量和初始化命令。
- 点击「组合分屏」，依次选择两个或更多现有标签，再选择平铺、左右或上下布局。
- 拖动分隔线调整比例，双击恢复等分；关闭组合只会拆组，不会主动结束其中的终端。
- 标签、窗格、搜索、滚动历史和字号均有键盘入口。

| 操作 | macOS | Linux |
| --- | --- | --- |
| 设置 | ⌘ , | Ctrl , |
| 快速切换 | ⌘ K | Ctrl Shift K |
| 收件箱 | ⌘ Shift I | Ctrl Shift I |
| 新建 / 关闭终端 | ⌘ T / W | Ctrl Shift T / W |
| 切换标签 | ⌘ [ / ] | Ctrl Shift [ / ] |
| 组合或调整分屏 | ⌘ D | Ctrl Shift D |
| 切换窗格 | ⌘ Shift 方向键 | Ctrl Shift 方向键 |
| 调整分隔线 | ⌘ Shift Option 方向键 | Ctrl Shift Alt 方向键 |
| 查找历史 / 搜索收件箱 | ⌘ F | Ctrl Shift F |

## 把服务器成果送到桌面

连接已启用托管的服务器后，在其终端或同一账号的独立 SSH 会话中执行：

```sh
retty send ./report.pdf
retty send --json -- "实验结果 01.csv" ./chart.png

# 独立 SSH、定时任务或 Agent 也可以使用绝对路径
~/.retty/remote/daemon send --json -- /path/to/report.pdf
~/.retty/remote/daemon outbox --json
~/.retty/remote/daemon cancel TRANSFER_ID
```

`send` 接收普通文件，支持多文件、空文件和含空格的 UTF-8 文件名；目录与符号链接会被拒绝。`--json` 返回传输 ID、文件名、大小、SHA-256 和创建时间。`queued` 表示服务器已经保存副本，不代表桌面已经接收，自动化脚本应检查退出码。

桌面离线时文件保留在服务器队列中。重新连接后可自动或手动接收，中断的下载会续传；桌面核对长度与 SHA-256 并保存收据后，服务器才清理排队副本。源文件不会被删除。

收件箱支持文本与图片预览、搜索、暂停、另存为、复制路径、系统默认应用打开和定位本机副本。默认自动接收不超过 128 MiB 的单个文件；大文件或收件箱总量超过 1 GiB 后需手动确认。Retty 不会自动执行收到的文件。

## 配置与隐私

配置默认位于 `$XDG_CONFIG_HOME/retty` 或 `~/.config/retty`，可用 `RETTY_CONFIG_DIR` 覆盖：

- `config.json`：服务器、工作页与行为设置。
- `state.json`：会话、标签与布局状态。
- `inbox/`：桌面收到的文件与接收记录。

环境变量和初始化命令以明文保存，请勿在其中存放口令。SSH 认证仍由系统 OpenSSH 处理；远端 daemon 使用用户私有目录和 Unix socket，不需要公开网络服务。

## 构建发布包与验证

```sh
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
scripts/bundle.sh
```

产物位于 `target/release/retty-<系统>-<架构>.tar.gz`，并附带 `.sha256` 文件。发布包包含当前平台桌面程序、原生 daemon 和两个 Linux 静态 daemon。

常用检查：

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
scripts/test-ssh.sh
```

`scripts/test-ssh.sh` 在本机回环地址启动隔离的 OpenSSH 服务，使用临时密钥和安装目录验证首次安装、架构选择、重复连接免上传、会话恢复、daemon 更新、转发和文件收件。桌面与系统集成的进一步测试见 [实现与验证](docs/progress.md)。

更多设计与内部协议说明：

- [产品设计](docs/design.md)
- [daemon 协议与生命周期](daemon/README.md)
- [网络通道](net/README.md)
