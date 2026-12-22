# 常见问题与排障（FAQ）

## 安装与平台支持

### macOS 首次打开提示「已损坏」或「无法验证开发者」？

当前 macOS 发布包使用本机 ad-hoc 签名（未做 Apple Developer 公证）。通过浏览器下载的 `.dmg` 会被系统附带 `com.apple.quarantine` 标记。

最省心的方式是通过 Homebrew Cask 或终端一键脚本安装与更新（均在严格校验 SHA-256 后自动处理 quarantine 标记）：

```bash
brew install --cask cyber-fishing/tap/retty
# 或无需 Homebrew：
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash
```

如果已手动下载并拖入 `/Applications/Retty.app`，核对 `.sha256` 一致后执行：

```bash
xattr -dr com.apple.quarantine /Applications/Retty.app
```

### Windows 版和 macOS / Linux 版的功能差异是什么？

Windows 版支持原生 ConPTY（PowerShell / `cmd.exe`）、系统 OpenSSH 远程连接、多页面/分屏、快捷键自定义、现代终端协议与自动更新。由于 `retty-daemon`、Unix 域套接字与 OpenSSH ControlMaster 依赖 Unix 语义，**本机/远端托管 daemon、双向文件收发箱与反向网络共享目前仅限 macOS 和 Linux 桌面端**。

### 更新 Retty 会杀掉我后台正在运行的 Shell 吗？

不会。关闭桌面窗口更新 `Retty.app` 或 Linux `.deb` 时，后台的 `retty --daemon` 与远端 `~/.retty/remote/daemon` 继续保持所有 Shell 运行。新版启动重连后，若旧 daemon 为协议 7–16 且仍有活跃终端，Retty 会平滑切换主控进程而保留旧 `pty-holder` 中的所有会话现场。

---

## 远端 SSH 与托管 Daemon

### 远端服务器需要安装 Rust、root 权限或 systemd 吗？

均不需要。macOS 与 Linux 桌面包已内嵌 Linux `x86_64` 与 `aarch64` 双架构静态 musl `retty-daemon`，首次 SSH 连接时自动识别架构、校验 SHA-256 并安装到远端用户的 `~/.retty/remote/` 下，不写任何全局系统目录，也不修改 `.bashrc` / `.zshrc`。

### 为什么某台服务器断线后没有继续自动重连？

`RecoveryCore` 会对网络波动按 `1 / 2 / 5 / 10 / 30 / 60s` 退避重试，但遇到以下三种情况会主动停止重试：
1. 你在界面中主动点击了断开；
2. SSH 认证失败（例如密钥未加载、需要交互式口令或 2FA）；
3. 远端主机密钥变更校验失败（`Host key verification failed`）。

在终端或设置里重新触发连接，或先在普通终端跑一次 `ssh <host>` 确认认证与主机密钥无误即可恢复。

### 远端网络传输大量已压缩数据时能否关闭 SSH 压缩？

可以。新建 SSH 连接默认启用无损压缩；如果在高速内网或频繁传输已压缩大文件，启动 Retty 前设置环境变量 `RETTY_SSH_COMPRESSION=0` 即可关闭。

---

## 端口转发与网络共享

### 点击远程终端里的 `localhost:8080` 没有自动触发转发？

请核对两点：
1. 链接必须带 scheme（如 `http://localhost:8080` 或 `https://127.0.0.1:8443`）；裸文本 `localhost:8080` 不会被当作 URL 解析。
2. 远端服务必须真实在对应端口监听；如果远端拒绝连接，首次访问浏览器时会返回关闭并在转发抽屉中展示具体错误原因。

### 开启「共享本机网络」后，为什么部分程序不走代理？

默认无特权 `Env` 模式通过 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY=socks5h://...` 生效，仅对读取代理环境变量的程序有效（且服务器 `sshd_config` 需允许 `AllowTcpForwarding`）。

在 Linux 服务器上如需让忽略代理环境变量的程序透明走本机网络，可在远端显式安装隔离辅助进程：

```bash
sudo retty-net-helper install
```

它仅挂载在 Retty 会话专属 cgroup，不改全局 `iptables` 或 `/etc/resolv.conf`；如不再需要，随时可 `sudo retty-net-helper uninstall`（或 `sudo systemctl disable --now retty-net-helper`）停用。

### 运行 `sudo retty-net-helper install` 提示 `missing prerequisites for eBPF helper: bpftool` 怎么办？

`retty-net-helper` 不会自动调用系统包管理器，需先在目标 Linux 机器上安装对应工具链再重试：

```bash
# Ubuntu（务必同时装 linux-tools-$(uname -r)）
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev linux-tools-common "linux-tools-$(uname -r)"

# Debian 12+
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev bpftool

# Fedora / RHEL / Rocky / Alma
sudo dnf install -y clang kernel-headers bpftool

# Arch Linux
sudo pacman -S clang linux-api-headers bpf
```

如果 `bpftool` 装在非标准目录（`/usr/{sbin,bin}` 与 `/usr/local/{sbin,bin}` 之外），软链到标准路径即可：`sudo ln -sf "$(command -v bpftool)" /usr/local/bin/bpftool`。完整 6 项前置依赖与 Ubuntu 自定义内核处理方式见 [端口转发与网络共享](/guide/networking#前置系统依赖)。

---

## Agent 草稿本与排障

### Agent 启动后草稿本没有自动同步回复怎么办？

在对应的 Retty 终端内运行诊断命令查看上下文、注册态与钩子探针：

```bash
retty context --json
retty verify --json
```

常见排查项：
- 确认当前终端是在 Retty 内启动且继承了 `RETTY_SOCKET`、`RETTY_CLI` 与 `RETTY_SESSION_ID`；
- 确认 Agent 已按 `retty skill --setup` 接入 `retty hook stop`（或手动降级调用 `retty note`）；
- 若是子代理进程触发，Daemon 会按规范子代理字段故意跳过，以防覆盖主对话草稿本。

### 如何清理缓存或重置配置？

- **远端/本机剪贴板粘贴缓存**：位于 `~/.retty/cache/`（上限 `8 GiB`，超过 24 小时自动清理），可安全手动清空。
- **桌面端配置目录**：位于 `~/.config/retty`（macOS / Linux）或 `%LOCALAPPDATA%\Retty`（Windows），可通过 `RETTY_CONFIG_DIR` 指定独立隔离目录用于测试或复现问题。
- 遇到异常请附带 `retty --version`、系统版本与复现步骤前往 [GitHub Issues](https://github.com/cyber-fishing/retty/issues) 反馈。
