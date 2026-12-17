<p align="center">
  <img src="assets/icon.svg" alt="Retty 图标" width="128" />
</p>

# Retty

> 面向本地与云服务器的原生终端工作区。

Retty 用 Rust 和 Rune 构建。打开窗口即可输入命令。通过 SSH 连接后，Retty 会识别服务器平台，按需部署或复用 daemon。远端无需预装 Rust 或 systemd 服务。

Linux 原生窗口示例　[轻提示与状态图标](docs/screenshots/toast.png) · [页面总览](docs/screenshots/pages.png) · [收发箱](docs/screenshots/transfers.png)

## 能做什么

- 关闭窗口后，daemon 继续托管终端。重新连接可挂回原来的 Shell、进程、目录和画面。
- 在设置里添加 SSH 地址或导入主机别名。托管终端和文件共用 SSH 连接，网络转发按需建立独立连接。
- 用页面整理项目。选择已有标签组合分屏，拖动分隔线调整尺寸，随时拆分并保留原进程。
- 从桌面粘贴图片给远端 Agent，在收发箱双向交付文件。Agent 只需要 daemon 随附的 CLI。
- 对远程 localhost 链接按需转发端口，也可以通过反向 SOCKS 共享本机网络。
- 在设置中切换主题、强调色、界面与终端字体、语言、动态效果和状态栏图标。内置 JetBrainsMonoNL Nerd Font Mono。

## 运行

### 从 GitHub Releases / Actions 下载与自动更新

已发布的正式版本可在 [GitHub Releases](https://github.com/cyber-fishing/retty/releases) 下载；开发期产物也可在 [Desktop installers](https://github.com/cyber-fishing/retty/actions/workflows/desktop-packages.yml) 的运行页底部 Artifacts 下载。每个平台均附带安装包、便携包和 SHA-256 校验文件。

| 平台 | Actions 产物 | 安装包 | 便携包 |
| --- | --- | --- | --- |
| Mac，Apple Silicon | `retty-macos-arm64` | DMG | tar.gz |
| Mac，Intel | `retty-macos-x86_64` | DMG | tar.gz |
| Linux，x86_64 | `retty-linux-x86_64` | DEB，amd64 | tar.gz |
| Linux，ARM64 | `retty-linux-arm64` | DEB，arm64 | tar.gz |
| Windows，x64 | `retty-windows-x86_64` | 当前用户 MSI | ZIP |

- **自动更新**：Retty 默认在后台检查 GitHub Releases 新版本（可在「设置 → 行为」中关闭或手动检查），下载前强制校验 SHA-256 摘要，并校验解压后的版本与签名。
  - 可写的 macOS `Retty.app` 与便携目录支持一键原子替换并重启；Windows MSI 安装版会启动新版安装包完成升级；Debian/APT 安装版或只读目录会下载校验好的安装包并提示安装命令，不覆盖系统包管理器目录。
  - 命令行支持 `retty --check-update` 检查更新、`retty --update` 执行校验并更新。
- **发布流水线**：推送 `v*` 标签或在 GitHub Actions 手动勾选 `publish_release` 运行 `Desktop installers` 工作流，会在五个平台全部构建校验通过后自动发布 GitHub Release 与 `SHA256SUMS.txt`。

Windows 版使用 ConPTY、本机 PowerShell 和系统 OpenSSH，支持本地终端与普通 SSH。终端持久化、自动部署 daemon、收发箱、远端图片粘贴和反向共享目前仅在 macOS 和 Linux 桌面端可用。macOS 使用本机临时签名，Windows 安装包未做发布者签名。

### 在 Mac 上构建

准备稳定版 Rust 和 Xcode 命令行工具。在仓库根目录运行以下命令。

```sh
./scripts/build-macos.sh
open target/release/Retty.app
```

需要拖放安装包时，直接运行 `./scripts/build-macos.sh --dmg`。这条命令会完成同一套构建，并生成 `target/release/Retty-<版本>-<架构>.dmg` 和校验文件。打开镜像，把 Retty 拖到「应用程序」。脚本按实际编译出的 `arm64` 或 `x86_64` 命名。

首次构建会通过 rustup 补齐两个 Linux musl 目标，供 Retty 自动部署远端 daemon。缺少 macOS SDK 时，可先运行 `xcode-select --install`。默认使用本机临时签名，未做 Apple 公证。

### 发布包

macOS 解压后打开 `Retty.app`，Linux 运行 `./retty`。主程序内嵌 Linux x86_64 和 ARM64 静态 daemon，可以单独复制。包内也保留原生 daemon 和独立的 Linux 载荷。

在 Linux 上运行 `./scripts/build-linux.sh` 生成 DEB 及归档，需要 `dpkg-dev` 和 `desktop-file-utils`。在 Windows x64 的 PowerShell 7 中运行 `./scripts/build-windows.ps1` 生成 MSI 和 ZIP，需要 Rust MSVC、Windows SDK 和 WiX 3。默认输出目录分别为 `target/release` 和 `target/installers`。

### 从源码运行

使用较新的稳定版 Rust。macOS 需要 Xcode 命令行工具。项目固定了 Rune 和 Cargo 补丁版本，构建命令均使用 `--locked`。

```sh
./run.sh
```

启动脚本沿用 Pica 的发布版优先流程。每次先调用 `scripts/bundle.sh` 构建并打包，再启动本次生成的优化版本。macOS 从 `target/release/Retty.app` 启动，Linux 从 `target/release/retty` 启动。只构建时可直接运行打包脚本。设置 `CARGO_TARGET_DIR` 可以更换输出目录。

## 连接服务器

在「设置 → 服务器」中添加一台服务器，或从 `~/.ssh/config` 和其中的 Include 导入具体 Host 别名。支持 `dev@host:2222`、`ssh -p 2222 dev@host`、`ssh://dev@host:22` 等地址。

保存和导入只写入配置。点击侧栏「机器」旁的 **+**，搜索并选择已保存的机器。连接后机器出现在侧栏，点击机器名可以随时回到该机器上未分组的终端。新服务器默认启用会话托管。普通 SSH 可用于交互登录，文件收发和远端剪贴板缓存需要托管连接。

### daemon 自动化

Retty 在每次建立托管连接时都会检查远端状态。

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
| 协议 7 至当前版本的旧构建仍有活跃终端，文件通道空闲 | 自动切换核心进程。新会话使用当前构建的 PTY 进程，旧会话按 ID 继续访问原进程，保留 Shell、历史和画面 |
| 协议 4 至 6 仍有活跃工作，或文件正在传输 | 更新磁盘程序，保留旧进程和会话，待空闲后再次连接完成切换 |
| 本地没有匹配载荷，但服务器已有兼容 daemon | 直接复用现有服务，不误报为必须重新安装 |
| 协议不兼容且仍有活跃工作 | 保持原进程并报告错误，不强制结束用户任务 |

添加或编辑服务器时，输入停止约半秒后会探测目标 SSH 端口。连接列表探测选中和悬停的服务器。测量值是 TCP 建连耗时，认证仍由 SSH 处理。Retty 通过 `ssh -G` 读取实际主机和端口，遇到跳板机或代理命令时跳过直连探测，显示「—」。探测失败时显示「不可达」，仍可保存配置或手动重试。

远程托管会话建立后，打开右上角「工具 → 连接」可查看经过当前 SSH 隧道的 daemon 请求往返延迟，每 10 秒刷新一次。普通 SSH 使用端口建连耗时，每 30 秒刷新一次。本机不显示延迟。

每个 daemon 都有源码和依赖锁文件生成的构建指纹。因此，即使包版本号与协议号没有变化，代码更新也能被识别并自动升级。

远端文件位于 `~/.retty/remote/`。主程序为 `daemon`，`bin/retty` 与 `bin/retty-daemon` 是入口链接。核心服务监听用户私有的 `daemon.sock`，不同构建的 PTY 进程各自使用 `daemon.sock.h`、`daemon.sock.i` 等私有套接字。无需 sudo，不开放公网端口，不修改 Shell 配置文件。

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
- 重新挂接不会重复执行页面初始化命令，也不会重放未确认的输入。
- 托管会话意外断线后，Retty 按 1、2、5、10、30、60 秒的间隔重试，之后每分钟一次。只重新挂接原会话。主动断开、常见 SSH 认证失败或主机密钥错误会停止自动重连。
- 服务器重启或 PTY 进程消失后，在线恢复会提示原会话已结束。手动重建会开启新的 Shell 并执行页面初始化命令。重新打开工作区仍按页面定义重建丢失的普通标签。
- 若检测到 Linux 登录策略可能在 SSH 注销时终止任务，连接详情会显示提醒。检测依赖当前 SSH 会话范围和 logind 的可用信息，未提示也不能保证任务持续运行。Retty 不更改服务器的登录策略。
- 关闭标签时检查前台进程组和备用屏幕。检测到运行中的任务或无法判断时会请求确认。托管终端还可以选择「后台运行」，点击标签栏的时钟箭头依次恢复。Shell 内置命令、后台进程和未启用作业控制的程序可能无法识别。
- 「共享本机网络」默认关闭；开启后，新终端通过反向 SOCKS 获得代理环境变量。
- 鼠标移到可打开的链接上时会显示手形光标并高亮对应文字。单击后高亮短暂加深，系统会打开浏览器。远程终端中的回环地址（如 `http://localhost:8888`）会自动创建或复用本机端口转发。
- 支持 OSC 8 标注的 HTTP(S) 超链接。登录页把长网址分成多行显示时，每段和按钮文字都可以打开程序提供的完整地址。托管会话需要协议 8 或更高版本的 PTY 进程。旧进程无法恢复已经丢弃的链接信息。
- 终端程序接管鼠标时，按住 Ctrl（macOS 为 ⌘）再点击链接。拖动可选择文本，按住 Shift 可强制选择。
- 机器名旁的地球图标表示已共享本机网络，双向箭头旁的数字表示转发端口数。收起侧栏后，当前机器的图标显示在标签栏。点击图标可管理连接。

### 终端兼容性

程序启用增强键盘模式后，Retty 可区分 Shift+Enter、Ctrl+Enter、Alt+Enter 和普通 Enter。具体换行键由程序决定。普通屏幕改变列数时重排文本，复制跨行网址或长命令时仅保留真实换行。

当前 daemon 使用协议 10。托管和 SSH 会话按各自 PTY 进程报告的能力处理链接、颜色查询、历史复制与内联图片。已有会话保留启动时的解析器。升级后在新标签中运行程序即可使用新能力。详见[终端协议与六种 CLI 的验收范围](docs/terminal-compatibility.md)。

### 通信与只读观察

Retty 在新建 SSH 连接时默认请求 OpenSSH 无损压缩，覆盖终端输入、画面、文件、粘贴、端口转发和反向 SOCKS。实际是否压缩由两端协商。已有连接沿用原来的协商结果。本机 Unix socket 不压缩。

托管模式将终端和文件与转发流量分开，首次使用网络转发时会增加一次 SSH 登录。普通 SSH 为保留交互认证，复用同一条连接。根据 [OpenSSH 的压缩说明](https://man.openbsd.org/ssh_config.5#Compression)，应避免让不受信任的转发流量与敏感数据共享压缩连接。如果需要混用，或高速局域网的 CPU 开销高，请以 `RETTY_SSH_COMPRESSION=0` 启动 Retty 并重新建立连接。

在托管终端所在的机器上，运行 `retty sessions` 查看会话 ID，再用 `retty observe 会话ID` 只读跟随当前文本画面。支持多个观察端，按 Ctrl+C 退出观察。观察端不会向原程序发送键盘输入或改变窗口大小。此功能需要协议 7 或更高版本。它沿用同一系统账号的访问权限，不能用来给其他账号授权。

## 机器、页面与分屏

机器（Machine）是运行终端的环境。页面（Page）是你在一台机器上创建的终端集合。标签（Tab）切换单个终端或一组分屏。首次连接直接进入终端，侧栏只列出你创建的页面。

点击机器旁的「… → 新建页面」或使用快捷键。打开页面总览能看到各页面的终端快照。可用方向键选择、回车跳转，也可直接点击卡片。选中后侧栏会定位并展开目标。Esc 取消，浏览和搜索不会自动连接。

- 双击页面名称可改名；页面可设置默认目录、环境变量和初始化命令。
- 打开当前标签的下拉菜单，选择「组合分屏」，依次选择两个或更多现有标签，再选择平铺、左右或上下布局。
- 拖动分隔线调整比例，双击恢复等分；关闭组合只会拆组，不会主动结束其中的终端。
- 标签、窗格、搜索、滚动历史和字号均有键盘入口。

| 操作 | macOS | Linux |
| --- | --- | --- |
| 设置 | ⌘ , | Ctrl , |
| 页面总览 | ⌘ K | Ctrl Shift K |
| 新建页面 | ⌘ N | Ctrl Shift N |
| 粘贴文本、图片或文件 | ⌘ V | Ctrl Shift V |
| 收发箱 | ⌘ Shift I | Ctrl Shift I |
| 终端与草稿本切换（当前会话已注册） | ⌘ Shift E | Ctrl Shift E |
| 把草稿插入终端 | ⌘ Enter | Ctrl Enter |
| 新建 / 关闭终端 | ⌘ T / W | Ctrl Shift T / W |
| 切换标签 | ⌘ [ / ] | Ctrl Shift [ / ] |
| 组合或调整分屏 | ⌘ D | Ctrl Shift D |
| 切换窗格 | ⌘ Shift 方向键 | Ctrl Shift 方向键 |
| 调整分隔线 | ⌘ Shift Option 方向键 | Ctrl Shift Alt 方向键 |
| 查找历史 / 搜索收发箱 | ⌘ F | Ctrl Shift F |

## 剪贴板

在 Retty 里用 ⌘ V 或 Ctrl Shift V 粘贴截图。桌面读取剪贴板，将 PNG 写入当前机器的 `~/.retty/cache/`，然后把路径插入原终端，由你决定何时提交。远端无需 X11 显示服务。普通 Ctrl V 仍交给终端程序。Linux 上 Rune 读取为空时可用 `wl-paste` 或 `xclip` 兼容读取。

本机粘贴文件使用原路径，远端粘贴文件先传到目标机器的缓存。上传期间有小图标。若期间继续输入或正在用输入法组字，上传完成后点击标签栏的发送图标即可手动插入路径。完成时如果原终端已失焦或关闭，路径不会写进其他终端。缓存总量上限为 8 GiB，每次写入时清理已超过 24 小时的条目。普通文本直接粘贴，可能执行命令的多行文本保留浮动确认。

## 终端与草稿本

Agent 注册后，标签栏才会显示「终端 / 草稿本」。焦点留在终端。打开草稿本可以引用终端选区，编辑草稿，或把草稿发给当前 Agent。没有开启括号粘贴的终端会收到多行草稿的文件路径。

设置里会显示当前 Agent 的恢复方式。

- **跟随对话恢复**。在同一台主机上用同一 Agent 恢复原对话（例如 `codex resume`），再打开草稿本，就能看到这台桌面保存的草稿、历史、置顶和附件引用。换到新终端后，旧终端自动解绑。原附件文件仍需保留。
- **仅当前终端**。宿主没有提供稳定的对话 ID、钩子尚未适配或服务仍是协议 15 时，草稿仅留在当前终端标签中。关闭标签后无法按 Agent 名称或工作目录找回。

首次接入或更新钩子可使用「设置 → 行为」里的 Agent 引导词。每个新终端的启动钩子都要执行 `register --ensure`。手动检查时，在目标终端运行 `"$RETTY_CLI" context --json`，核对 `session_id` 和 `RETTY_SESSION_ID`，确认 `session_agents` 包含当前 Agent。在协议 16 下，还可以核对 `agent_session_id` 和宿主的对话 ID。详见[会话状态、接入与测试](docs/design.md#76-agent-会话与草稿本)。

## 收发箱

收发箱与连接共用右上角的「工具」入口。

### Agent 发到桌面

在托管终端或同一账号的独立 SSH 会话中执行下列命令。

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

默认自动接收不超过 128 MiB 的文件。单个文件更大或累计超过 1 GiB 时需手动接收。点击已收文件名或在搜索结果中按回车，用系统默认应用打开。悬停可以定位到 Finder 或文件管理器。收件后不会自动打开或执行任何文件。

### 桌面发给 Agent

在「收发箱 → 收发文件」里选择机器和文件。可单独连接托管机器收发文件，无需启动 Shell。桌面优先使用 rsync，失败后尝试 scp，最后可以复用 SSH 直接传输。接收端校验 SHA-256 后发布独立副本。同名文件分目录保存。发送记录可以复制目标路径。

Agent 在目标机器上运行下面的命令查看收到的文件。

```sh
retty inbox --json
# 独立 SSH 会话也可以使用已部署的入口
~/.retty/remote/bin/retty inbox --json
```

每条记录包含 `id`、`path`、`bytes` 和 `received_at`。文件保存在目标账号的 `~/.retty/inbox/`，由收件人按需移走或删除。主动发送的文件与临时剪贴板缓存分开。单个文件上限为 4 GiB，一次最多 256 个文件。

## 状态提示

操作反馈在右下角短暂出现。提示不获取焦点，鼠标可以穿过提示选择终端文本。端口转发和反向共享在 SSH 确认后显示小箭头。支持 [OSC 7501](https://control-codes.page/osc/program-status/) 的程序可在对应标签、后台页面或折叠的机器行显示状态。脚本可用以下方式测试。

```sh
printf '\033]7501;state=blocked:kind=question\007'
printf '\033]7501;state=clear\007'
```

## 配置与隐私

配置默认位于 `$XDG_CONFIG_HOME/retty` 或 `~/.config/retty`，可用 `RETTY_CONFIG_DIR` 覆盖：

- `config.json`：服务器、页面与行为设置。
- `state.json`：会话、标签与布局状态。
- `inbox/` 保存桌面收到的文件与收据，`sent.json` 记录最近 256 次成功发送的目标路径。

环境变量和初始化命令以明文保存，请勿在其中存放口令。SSH 认证仍由系统 OpenSSH 处理；远端 daemon 使用用户私有目录和 Unix socket，不需要公开网络服务。

## 构建发布包与验证

```sh
scripts/bundle.sh
```

打包脚本从当前工具链寻找 `rust-lld`。缺少 Linux musl 目标时会通过 rustup 安装。macOS 本地构建会检查 Info.plist、生成多尺寸图标、进行临时签名并校验签名。分发给其他用户时仍需按发布环境处理 Developer ID 签名和公证。

产物位于 `target/release/retty-<系统>-<架构>.tar.gz`，并附带 `.sha256` 文件。发布包包含当前平台桌面程序、原生 daemon 和两个 Linux 静态 daemon。

常用检查：

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
scripts/test-ssh.sh
RETTY_TEST_SLOW_LINK=1 scripts/test-ssh.sh
RETTY_TEST_COMPRESSION=1 scripts/test-ssh.sh
```

`scripts/test-ssh.sh` 在本机回环地址启动隔离的 OpenSSH 服务，使用临时密钥和安装目录验证首次安装、架构选择、重复连接免上传、会话恢复、daemon 更新、转发和文件收件。桌面与系统集成的进一步测试见 [实现与验证](docs/progress.md)。

可用 [macOS 原生窗口回归](docs/macos-testing.md) 验证打包后的链接点击、输入与分屏。另见 [终端性能复测](docs/terminal-performance.md) 和 [图片协议兼容性](docs/graphics-compatibility.md)。

更多设计与内部协议说明

- [产品设计](docs/design.md)
- [架构与状态约束](docs/architecture.md)
- [daemon 协议与生命周期](daemon/README.md)
- [网络通道](net/README.md)
