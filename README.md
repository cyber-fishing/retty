# Retty

Retty 是用 Rust 和 Rune 编写的原生终端。首次启动直接进入本机 Shell。左栏按设备归组工作页，顶部切换终端标签，右边可常驻一块监控终端。连接、端口转发和网络共享收在工具栏里。云端任务生成的文件可以通过 `retty send` 直接送到桌面收件箱。

## 启动

解压发布包，保留同目录的 `retty-daemon` 和 `daemons/`，运行 `./retty`。桌面端需要 Linux 或 macOS、可用的图形环境和等宽字体。中文需要系统安装相应字体。连接服务器使用系统 OpenSSH 客户端。

从源码运行需要较新的稳定版 Rust。本项目固定了 Rune 与其 Cargo 补丁的 Git 版本。首次构建请在仓库根目录运行以下命令，确保本机架构的服务端程序一并生成。

```sh
cargo build --workspace --locked
cargo run --locked -p retty
```

## 添加与导入服务器

- 点左下角的「添加服务器」，填写主机或 SSH 别名。用户名、端口和密钥路径留空时由 OpenSSH 决定。「保存并连接」会创建工作页并发起连接。
- 点「导入服务器」，勾选从 `~/.ssh/config` 与 `Include` 发现的具体 Host 别名。Retty 保留别名，登录时仍由 OpenSSH 解析密钥、跳板机等设置。扫描由后台线程完成，不执行 `Match exec`，会跳过通配符与否定模式。候选达到 8 台时可筛选名称或地址，点「只选匹配」可以一次选出目标机器。
- 也可粘贴地址，每行一台，再点「预览地址」。可用 `build`、`dev@host:2222`、`ssh -p 2222 dev@host`、`ssh -p2222 dev@host`、`ssh://dev@host:2222`、`dev@[::1]:22`。导入前可核对重复和跳过的数量。每台选中的服务器会有一个「常用」工作页，点击工作页才开始连接。
- 新服务器默认开启「在服务器上保留会话」。旧配置中没有此选项的服务器继续使用普通 SSH，可在设备设置中开启托管。更改地址、账号或托管模式前请结束该设备上的关联标签。

### 远程会话

自动部署要求可信主机记录、可免交互登录的密钥或 SSH agent、允许 Unix socket 转发的 OpenSSH 服务，以及可写、可执行的用户主目录。Retty 不保存 SSH 密码。首次验证主机、密码登录或环境不支持时，可在失败的标签中点「普通 SSH」，该操作会打开单独的交互登录标签。原标签的会话标识会保留，可返回重试。

连接时 Retty 检测系统、CPU 与主目录。它通过同一 SSH 连接比较 SHA-256，仅在内容变化时传输服务端程序，校验摘要和版本后再原子替换。服务器需要 `sh`、`uname`、`mktemp`、`sha256sum` 或 `shasum` 等常用命令。安装目录为 `~/.retty/remote`，服务只监听用户私有的 `daemon.sock`，无需 sudo、开放公网端口或远程安装 Rust。

- 「断开并保留会话」会断开该设备的托管连接并收回转发，远程进程继续运行。重新连接会优先挂回原会话。关闭在线标签会终止它的进程，关闭离线标签只能移除本地记录。
- 挂回原会话会保留其进程和变量。若主机重启或会话消失，Retty 会用工作页目录、环境变量和初始化命令重建并提示。未确认的输入不会重放。服务器的登出清理策略、重启或管理操作仍可能结束后台进程。
- 「共享本机网络」默认关闭。开启后通过 SSH 反向 SOCKS 转发，给新终端设置代理环境变量。只影响支持这些变量的应用。关闭不会修改已有 Shell 中的变量。
- 按住 ⌘ 或 Ctrl 点击远程终端打印的本地 HTTP(S) 链接，会按需创建仅监听本机回环地址的端口转发并打开浏览器。本机同端口已占用时会重新分配，路径、查询参数和片段保留。可从工具栏复制地址、固定或关闭转发。手动嵌套 SSH 无法自动判断下一跳。

### 服务器二进制

发布脚本生成 Linux x86_64 和 ARM64 静态服务端，文件名为 `retty-daemon-linux-x86_64`、`retty-daemon-linux-aarch64`。macOS 主机使用 `retty-daemon-macos-x86_64` 或 `retty-daemon-macos-aarch64`，需要另行在相应平台构建。Retty 依次查找 `RETTY_DAEMON_DIR`、客户端旁的 `daemons/`、配置目录下的 `daemons/`，同系统同架构还可用客户端旁的 `retty-daemon`。没有匹配文件时可复用已安装且版本一致的程序。请仅使用可信构建。

```sh
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
scripts/bundle.sh
```

产物位于 `target/release/retty-<系统>-<架构>.tar.gz`，同目录有 `.sha256` 校验文件。发布包包含当前平台桌面程序、原生 daemon 和两个 Linux 静态 daemon。

Linux 桌面端默认链接构建机的系统库。需要兼容旧版 glibc 时，可设置 `RETTY_LINUX_SYSROOT` 指向同架构的 Debian 布局 sysroot 再执行 `scripts/bundle.sh`。目录需包含 libc 开发文件、启动对象和运行库，库的符号链接应在该目录内解析。此选项只改变两个原生程序的链接步骤。`readelf --version-info` 可用于检查产物实际引用的 glibc 符号。

## 从云端收文件

1. 在 Retty 中连接开启了「在服务器上保留会话」的设备，首次连接会安装 daemon 和 CLI。也可以在「收件箱 → 服务器」点「连接收取」。单独收件不会新建终端、运行工作页初始化命令或开启网络共享。
2. 在这台服务器的托管终端中执行以下命令，或者点「复制给 Agent」，把说明发给云端 Agent 并告诉它要交付的文件。

```sh
retty send ./report.pdf
retty send --json -- "实验结果 01.csv" ./chart.png
```

3. 点击左栏「收件箱」查看来源、大小、进度、传输速度和接收时间。可按文件名、服务器名或 Agent 返回的传输 ID 搜索。同名文件也能用 ID 区分。新文件只更新角标，终端仍能正常输入。

### 查看和保存

- 点文件名预览本机副本，或在搜索框按 Enter 预览第一项已收文件。Esc 返回原来的搜索结果。UTF-8 报告、CSV、代码和日志按纯文本显示，最多预览开头 16 KiB 或 240 行，支持选择和复制。长文本会标明截断。图片支持 PNG、JPEG、GIF 和 WebP 的首帧，图片预览限制为 16 MiB、1600 万像素，最长边不超过 8192 像素。底部可以复制接收时的 SHA-256 和完整传输 ID。
- 需要完整文件时，点「打开」使用系统应用，或点「另存为」保存到其他位置。也可拖动左侧文档图标把副本放到文件管理器，复制本机路径或定位文件。删除收件副本需要二次确认，不影响源文件。Retty 不会自动打开或执行收到的文件。
- 传输中可以点「暂停」，其他文件仍可接收。重开窗口后，点「继续」从原进度收取。重新导入同一台服务器时，Retty 会按文件标识和完整元数据接回未完成的传输。离线条目可点「清除进度」，二次确认后仅删除本机未完成的副本。

「设置 → 自动接收文件」默认开启。单个文件不超过 128 MiB，且接收后收件箱总量不超过 1 GiB 时会自动下载。其余文件会留在「待接收」，由你点「接收」。可关闭自动接收，改为逐个确认。单文件上限为 4 GiB，每个 daemon 可以排队 256 个文件，队列总容量为 8 GiB。

### 给 Agent 的命令

```sh
# 托管终端里也可以直接引用 CLI 的绝对路径
"$RETTY_CLI" send --json -- "./results/final report.pdf"

# 独立 SSH 会话或定时任务中使用已部署的程序
~/.retty/remote/daemon send --json -- /path/to/report.pdf
~/.retty/remote/daemon outbox --json
~/.retty/remote/daemon cancel TRANSFER_ID
```

- `send` 读取当前账号有权访问的普通文件，支持空文件、多文件和含空格的 UTF-8 文件名。`--` 之后的值按路径处理。符号链接和目录会被拒绝，需要发送目录时请先打包。发送前会检查整批路径。
- 成功后输出 `queued`。`--json` 返回数组，每项包含 `id`、`name`、`bytes`、`sha256` 和 `created_at`（Unix 秒）。**入队表示服务器已保存副本，桌面可能仍然离线。** 脚本应检查退出码。指定的路径未通过整批检查时，命令退出码非零，`--json` 输出 `[]`。执行中途失败时退出码也非零，成功入队的文件和 ID 仍会随 JSON 返回。可用 `outbox` 查询仍在队列中的文件。`cancel` 仅撤回排队副本，已传到设备的内容不会远程删除。
- 桌面离线时服务器保留副本。服务器重启后，已安装的 `~/.retty/remote/daemon` 可以在 `send`、`outbox` 或 `cancel` 时按需启动同目录的服务。下次连接该服务器时，Retty 会自动发现待收文件。使用独立 SSH 会话时要与托管终端使用同一系统账号。普通 SSH 模式本身不提供收件通道。
- 文件由独立通道经现有 SSH 隧道传输。新版服务端按桌面接收速度限制预发数据量，减少大文件对终端回显的影响。中断后可以续传。桌面核对 SHA-256 和长度，保存文件与收件记录后才确认接收。服务器随后清理排队副本，源文件保留。同名文件按传输 ID 分开存放。多台电脑连接同一账号会共享一个发件队列，已确认的文件不会再向后来连接的电脑分发。
- 桌面副本位于配置目录下的 `inbox/<传输 ID>/files/`，服务器队列位于 `~/.retty/remote/daemon.sock.outbox/`。本机开启会话保留时，本机 daemon 也可收件。显式指定实例可使用 `retty --socket PATH send FILE`，或设置 `RETTY_SOCKET`。安装不会修改 Shell 配置文件。

## 操作

| 操作 | macOS | Linux |
| --- | --- | --- |
| 设置 | ⌘ , | Ctrl , |
| 收件箱 | ⌘ Shift I | Ctrl Shift I |
| 选择左、右终端 | ⌘ Shift ← / → | Ctrl Shift ← / → |
| 调整分屏宽度 | ⌘ Shift Option ← / → | Ctrl Shift Alt ← / → |
| 新建、关闭终端 | ⌘ T / W | Ctrl Shift T / W |
| 新建右侧终端，继承当前目录 | ⌘ D | Ctrl Shift D |
| 显示或收起右侧终端 | ⌘ Shift D | Ctrl Shift Alt D |
| 新建工作页 | ⌘ N | Ctrl Shift N |
| 左侧栏 / 右侧工具栏 | ⌘ B / ⌘ Shift B | Ctrl Shift B / Ctrl Shift Alt B |
| 查找历史 | ⌘ F | Ctrl Shift F |
| 复制选区 / 粘贴 | ⌘ C / V | Ctrl Shift C / V |
| 调整字号、恢复默认 | ⌘ + / − / 0 | Ctrl Shift + / − / 0 |
| 清空历史 | ⌘ K | Ctrl Shift K |
| 滚动历史 | Shift PageUp / PageDown，滚轮 | 同左 |

未启用括号粘贴的程序可能把换行当成回车。粘贴含换行内容时，Retty 默认展示预览。用 Ctrl Enter（macOS 为 ⌘ Enter）确认，Esc 取消。切换标签会丢弃未确认内容。

拖动标签到终端区域的左半边或右半边安排分屏。拖动中线调节比例，双击等分。窗口变窄时显示当前输入的终端，放宽后恢复分屏。双击工作页名称改名，齿轮编辑目录、环境变量和初始化命令。终端退出后按 R 重启，Enter 关闭。

## 配置与验证

设置中可调整字号、闲置转发保留分钟数、本机会话保留、OSC 52 写入剪贴板权限、换行粘贴确认、自动接收文件和减少动态效果。前两项会立即应用，本机会话保留在下一次启动生效。环境变量和初始化命令以明文写入配置，请勿在此存储口令。

离屏预览可用 `retty --snap settings.png --scene settings --at 0.6`。预览独立于日常工作区，可选 `split`、`pages`、`tools`、`settings`、`machine`、`import` 或 `inbox` 场景。

配置默认保存在 `$XDG_CONFIG_HOME/retty` 或 `~/.config/retty`。`config.json` 记录定义，`state.json` 记录会话与布局。可用 `RETTY_CONFIG_DIR` 覆盖。解析失败时以临时工作区启动并保留原文件。本机 daemon 的 socket 位于 `$XDG_RUNTIME_DIR/retty/daemon.sock` 或 `~/.retty/daemon.sock`。设置 `RETTY_NO_DAEMON=1` 可临时跳过本机 daemon，远程托管由每台设备的开关控制。

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
scripts/test-ssh.sh
RETTY_TEST_BUILD_DIR=target/debug scripts/test-desktop.py
# 构建发布包后，在隔离的 OpenSSH 与原生桌面窗口间测试收件
RETTY_TEST_NATIVE_SSH=1 RETTY_DAEMON_DIR="$PWD/target/release/daemons" scripts/test-ssh.sh
# 单独在往返 60 ms、下载 2 MiB/s 的模拟链路上测试续传与回显
RETTY_TEST_SLOW_LINK=1 RETTY_DAEMON_DIR="$PWD/target/release/daemons" scripts/test-ssh.sh
cargo test --release --locked -p retty perf_render -- --ignored --nocapture
target/debug/retty --snap split.png --scene split --at 1
```

`scripts/test-ssh.sh` 需要 Linux 普通用户、OpenSSH 服务端与客户端、Python 3。它在本机回环地址临时启动隔离的 SSH 服务，使用临时主机密钥、用户密钥和安装目录。`scripts/test-desktop.py` 需要先运行 `cargo build --locked --workspace`，并安装 Xvfb、xauth、xwininfo、libXtst 和 Python 3。它只在私有虚拟显示器中输入按键。设置 `RETTY_TEST_SCREENSHOTS` 并安装 Pillow 可保存截图。预览支持 `split`、`pages`、`tools`、`settings`、`machine`、`import`、`inbox`。更多实现与验证边界见仓库内的 [设计文档](docs/design.md) 和 [进度记录](docs/progress.md)。
