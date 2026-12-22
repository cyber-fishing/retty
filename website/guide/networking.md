# 端口转发、网络共享与 Mesh 互联

Retty 的网络层由 `#![forbid(unsafe_code)]` 纯 Rust crate `retty-net` 与可选的 Linux cgroup v2 eBPF 辅助进程 `retty-net-helper` 构成，把远程开发里最频繁的三件事——访问远程本地服务、让服务器复用本机网络、跨机器执行与传文件——做成零手工维护的默认能力。

---

## 按需与手动端口转发（点链接或一键填端口建隧道）

当远程终端输出了 `http://localhost:3000`、`http://127.0.0.1:8080`、`http://0.0.0.0:5173`、`http://[::1]:8000` 或带 `OSC 8` 超链接的本地地址时：

1. 直接点击链接（或在支持修饰键的配置下 `⌘/Ctrl + Click`），Retty 自动识别环回目标；
2. 优先在桌面端 `127.0.0.1` 独占绑定与远端相同的端口号（若已被占用，自动由系统分配端口，不向本机已有服务发起探测）；
3. 通过独立的网络 SSH ControlMaster（与终端/文件通道物理分离，防止大流量拖慢终端按键回显）复用 `ssh -W` 建立转发，并以浏览器打开重写后的地址（保留原路径、查询串与 fragment；当原链接是 `localhost` 时可保留主机名以匹配 TLS 证书与 Cookie）。

### 手动添加自定义转发（数据库 / RPC / 无链接服务）

对于 PostgreSQL（`5432`）、Redis（`6379`）、TensorBoard、Jupyter 或内网服务等不会在终端打印 HTTP 链接的端口，可打开 **工具 → 连接** 中的 **端口转发 → + 添加转发**：

- 填写远端端口或 `host:port`（例如 `5432` 或 `10.0.0.8:6379`）以及可选的指定本机端口（留空自动分配）；
- 手动创建的转发默认自动 **固定（Pinned）**，不会因闲置超时被回收，且内置自环防护拒绝把本地监听端口再次转发给自己。

### 自动回收与固定租期

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| 空闲租期 | `15 分钟` | 无活动连接、未固定且超租期后自动关闭监听并回收 |
| 回收检查间隔 | `5 秒` | 后台低开销扫描 |
| 半关闭宽限 | `30 秒` | 单侧 EOF 后另一侧最多保留 30 秒，防止僵死连接占槽 |

- WebSocket、SSE、HTTP keep-alive 等长连接活动期间永不误回收；
- 在转发抽屉中可手动 **固定（Pin）** 常用端口使其常驻，也可一键关闭；
- 新建 SSH 连接默认开启 OpenSSH 无损压缩（若传输已压缩数据可设环境变量 `RETTY_SSH_COMPRESSION=0` 关闭）。

---

## 可选本地网络共享（反向混合代理）

在没有公网出口或访问特定资源受限的服务器上，可以在机器设置或网络抽屉中按机器一键开启 **共享本机网络**：

- Retty 通过独立网络 ControlMaster 建立 SSH `-R` 反向混合代理通道（每个 Machine 基于 FNV-1a 稳定映射到远端 `127.0.0.1:20000..30000`，失败只给警告、绝不断开终端会话）；
- 驱动选择由纯核状态机 `NetworkModeCore` 管理，遵循严格权限分层：

| 驱动模式 | 原理 | 权限要求 | 适用场景 |
| --- | --- | --- | --- |
| **`Env`（默认无特权降级）** | 向托管会话注入 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY`（`socks5h://127.0.0.1:<port>`）与 `NO_PROXY` | 无需 root | 通用 Linux / macOS 服务器，支持 `curl`、Git、Go、Python、Node 等读取代理环境变量的工具 |
| **`eBPF`（Linux 可选透明桥接）** | 通过 `retty-net-helper` 在当前会话专属 cgroup 挂载 BPF 重定向 + Fake-IP DNS（`198.18.0.0/15`） | 仅需一次性显式 `sudo retty-net-helper install` | 让不读代理环境变量的二进制/构建工具/SDK 自动走本机网络，同时绝不污染宿主机其他进程 |

::: warning 为什么 `Auto` 永不静默降级到全局 TUN
`NetworkModeCore` 在 `Auto` 模式下只会在探测到已安装的 `retty-net-helper` 就绪时启用会话级 `eBPF`，否则直接优雅降级为无特权 `Env`，**绝不静默接管全局 TUN**。原因是全局 TUN 容易破坏 `sudo`、宿主机 `127.0.0.1` 语义以及本机已有代理/VPN（如 Tailscale、`dae`）路由。
:::

### 安装与隔离边界（`retty-net-helper`）

`retty-net-helper` 是与 `retty-daemon` 完全分离的独立 Linux 静态二进制，遵循最小权限原则：

- 仅在用户显式运行 `sudo retty-net-helper install` 后启用（不自动调用系统包管理器）；
- **绝不修改全局 `iptables`、`nftables` 或 `/etc/resolv.conf`**；
- 所有 BPF 挂载严格限定在 `/sys/fs/cgroup/retty.slice/session-<uid>-<id>`，默认直连回环（`127.0.0.0/8`、`::1`）、RFC1918 私网、链路本地与多播地址；
- 每次控制面 RPC 均通过内核 `SO_PEERCRED` 与 `/proc/<pid>` 校验调用方 UID，杜绝跨用户越权。

#### 前置系统依赖

执行 `sudo retty-net-helper install` 前，安装程序会预检以下 6 项 Linux 运行环境，缺少任一项都会直接报错退出：

| 依赖项 | 检查路径 / 要求 | 说明 |
| --- | --- | --- |
| **cgroup v2** | `/sys/fs/cgroup/cgroup.controllers` | 统一层级 cgroup v2（现代 systemd 发行版默认开启） |
| **bpffs** | `/sys/fs/bpf` | 已挂载的 BPF 文件系统目录 |
| **`clang`** | `/usr/bin/clang` 或 `/usr/local/bin/clang` | 安装时编译会话级 cgroup eBPF 目标文件 |
| **`bpftool`** | `/usr/sbin/bpftool`、`/sbin/bpftool`、`/usr/bin/bpftool` 或 `/usr/local/{sbin,bin}/bpftool` | 加载并挂载/卸载 cgroup BPF 程序（兼容 `bpftool v5.15+`） |
| **Linux UAPI 头文件** | `/usr/include/linux/bpf.h` | 提供内核 BPF 结构体与常量定义 |
| **systemd** | `/usr/bin/systemctl` 或 `/bin/systemctl` | 管理 `retty-net-helper` 系统服务 |

各主流发行版一键补齐工具链命令：

```bash
# Ubuntu（注意：必须同时装 linux-tools-$(uname -r)，仅装 linux-tools-common 运行时会报找不到对应内核版本）
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev linux-tools-common "linux-tools-$(uname -r)"

# Debian 12+
sudo apt-get update && sudo apt-get install -y clang linux-libc-dev bpftool

# Fedora / RHEL / Rocky / Alma
sudo dnf install -y clang kernel-headers bpftool

# Arch Linux
sudo pacman -S clang linux-api-headers bpf
```

验证工具就绪后安装（不需要时可随时卸载）：

```bash
bpftool --version
sudo retty-net-helper install

# 卸载并清理 systemd 服务与 BPF pin 目录
sudo retty-net-helper uninstall
```

::: tip `bpftool` 路径与自定义内核说明
- `retty-net-helper` 仅检查 `/usr/sbin`、`/sbin`、`/usr/bin`、`/usr/local/sbin`、`/usr/local/bin` 下的 `bpftool`（不扫任意 `PATH`）。若安装在其他自定义目录，可先软链：`sudo ln -sf "$(command -v bpftool)" /usr/local/bin/bpftool`。
- Ubuntu 若使用自定义/云厂商内核导致仓库里没有完全匹配的 `linux-tools-$(uname -r)`，可先装 `linux-tools-generic`，再将 `/usr/lib/linux-tools/*/bpftool` 软链到 `/usr/sbin/bpftool` 并确认 `bpftool --version` 正常输出。
:::

---

## 跨机 Mesh 互联（`retty peers` / `exec` / `send --to`）

当多台托管服务器同时连接到同一 Retty 桌面端（或经由 Mesh Relay 互联）时，你可以在任意一台机器的终端里直接查看其他在线节点、远端执行命令或点对点传文件，无需在服务器之间互相配 SSH 密钥：

```bash
# 列出当前在线的互联节点
retty peers --json

# 在目标节点上直接执行命令
retty exec <节点名> -- nvidia-smi

# 从当前服务器直接把文件发到另一台服务器
retty send --to <节点名> -- ./checkpoint.pt
```
