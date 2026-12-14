# retty-net

Retty 的链接识别、按需端口转发与本地网络共享（对应 `docs/design.md` 第 9、10 节）。使用标准库线程和 socket2，无异步运行时，`#![forbid(unsafe_code)]`。

## 模块

### `links`：终端文本中的链接

- `links_in(line)` / `link_at(line, column)`：找出一行中的 URL（返回字节区间）；`column` 是字符下标，宽字符到单元格的换算由调用方完成。
- 识别 `scheme://…`（http、https、file、ftp、ssh、git、ws、vscode 等任意 ≥2 字符的 scheme）以及 `mailto:`、`magnet:` 等少数无 `//` 的 scheme。
- 空白、控制字符、`<`、`>`、`"`、反引号、`|`、`\`、制表符边框（TUI 边框）与全角中文标点会结束 URL；末尾的 `. , ; : ! ? *` 会被去掉，`' ) ] }` 仅在不配对时去掉（Wikipedia 式的 `…_(language)` 会保留括号）。
- `classify(url)`：http/https 且主机为 `localhost`、`127.0.0.0/8`、`0.0.0.0`、`::1`、`::`、`::ffff:127.x` 时为 `Target::Loopback`，缺省端口按 scheme 取 80/443。`Target::connect_host()` 把 `0.0.0.0`/`::` 映射为对应的 loopback 地址，用于远端连接。
- `rewrite(target, local_port)`：生成 `scheme://127.0.0.1:<local_port><rest>`，路径、查询参数、fragment 原样保留（用户信息会被丢弃）。`rewrite_preserving_host` 在原链接使用 `localhost` 时保留该主机名。

### `forward`：按需转发与自动回收

- `ForwardManager::ensure(machine_id, connector, host, port)`：点击链接时调用。以 (Machine, 主机, 端口) 为身份复用映射；新建时在 `127.0.0.1` 上监听，优先直接绑定远端同号端口，若已占用则由系统分配，避免向占用端口的其他服务发起探测连接。并发调用同一目标只会创建一个监听。重复调用会刷新使用时间，并替换 connector（例如 SSH 重连后）。
- 托管机器按需建立独立的网络 ControlMaster，端口转发和反向 SOCKS 共用它。终端和文件走另一条连接。普通 SSH 保留一次交互登录。新建连接默认请求 OpenSSH 压缩，启动时可用 `RETTY_SSH_COMPRESSION=0` 关闭。
- 每个被接受的本地连接都会通过 `Connector` 单独打开一条到远程服务的字节流。`SshConnector` 使用 `ssh -W host:port`，经由 OpenSSH ControlMaster（`ControlMaster=auto`、`ControlPersist=10m`）多路复用，因此 Retty 能看到每一条 TCP/WebSocket 连接。`TcpConnector` 直接连接（本机与测试使用）。
- 失败处理：连接打不开时记录 `last_error`（例如 “remote service refused the connection (…stdio forwarding failed)” 或 ssh 的 stderr），并关闭浏览器一侧的 socket。下一条收到数据的连接会清除该错误。`probe(id, wait)` 可主动检查远端是否可达。
- 关闭：`close(id)`、`close_machine(machine_id)`（SSH 断线或移除 Machine 时）、`shutdown()`（最后一个句柄 Drop 时也会执行）都会停止监听，并中断活动连接（关闭 socket，kill 并回收 ssh 子进程）。

#### 回收策略

| 项 | 默认值 |
| --- | --- |
| 空闲租期 `DEFAULT_IDLE_LEASE` | 15 分钟 |
| 后台回收间隔 `DEFAULT_REAP_INTERVAL` | 5 秒 |
| 半关闭宽限 `HALF_CLOSE_GRACE` | 30 秒 |

- 只有满足 **无活动连接**、**未固定**、**距最近一次使用超过租期** 三个条件的映射才会被回收。“使用”包括创建、`ensure`、连接建立和连接结束。
- 长连接（WebSocket、SSE、keep-alive）在打开期间始终保持映射。
- `set_pinned(id, true)` 固定的映射永不回收；取消固定会重新计算一个完整租期。
- 一个方向收到 EOF 后，另一方向最多再保持 30 秒，避免对端不关闭导致连接永久计入活动数。

线程模型：每个映射一个 accept 线程（阻塞 accept，关闭时通过自连接唤醒），每条连接两个搬运线程，外加一个后台回收线程。

### `share`：可选的本地网络共享

- `NetworkShare::ssh_args()`：`-R 127.0.0.1:PORT -o ExitOnForwardFailure=no`，即 OpenSSH 反向动态转发（远端 loopback 上的 SOCKS5 入口，需要客户端 OpenSSH ≥ 7.6）。转发失败只会警告，不会断开会话。
- `control_args(enable)`：在已运行的 ControlMaster 上用 `-O forward` / `-O cancel` 增删该转发。
- `env()`：`ALL_PROXY`/`HTTP_PROXY`/`HTTPS_PROXY` 的大小写两种形式都设为 `socks5h://127.0.0.1:PORT`，`NO_PROXY`/`no_proxy=localhost,127.0.0.1,::1`。
- `shell_exports()`：`export K='V'; …; `，带正确的单引号转义，可直接作为远程命令前缀。
- `default_share_port(machine_id)`：基于 FNV-1a，每个 Machine 稳定落在 20000..30000。

## 限制与注意事项

- **只绑定 IPv4 loopback**：本地监听只在 `127.0.0.1` 上，`rewrite` 也总是生成 `127.0.0.1`。使用 `rewrite_preserving_host` 生成 `localhost` 链接时，依赖浏览器从 `::1` 回退到 `127.0.0.1`。
- **HTTPS 与主机名**：主机仍是 loopback，转发是纯 TCP，TLS 端到端不受影响；但 `rewrite` 把 `localhost` 改写成 `127.0.0.1` 后，只签发给 `localhost` 的证书会出现名称不匹配，此时请用 `rewrite_preserving_host`。基于主机名的 cookie、OAuth 回调地址、`*.localhost` 子域名同理（子域名不被识别为 loopback）。端口变化（原端口被占用时）也可能影响把端口写死在重定向或 CORS 配置里的应用。
- **远程端口检测**：`ssh -W` 在通道打开前不会给出信号，因此“远程服务拒绝连接”只能在第一条连接（或 `probe`）结束时得知；成功的 `probe` 总会等待完整的 `wait` 时长。
- **ssh 前提**：`SshConnector` 假设 Machine 的 ControlMaster 已由主会话建立（或可用密钥免交互登录）；没有 TTY 时无法输入密码。若 master 由 `ssh -W` 首次启动，它会以 `ControlPersist=10m` 在后台存活。`-W` 主机名在远端解析（`localhost` 可能先尝试 `::1`）。
- **端口占用判断** 通过 socket2 独占绑定回环地址。同端口被占用时交给系统分配新端口，不向本机已有服务发送探测连接。
- **崩溃遗留**：所有资源属于进程本身，客户端崩溃时由操作系统回收监听；后台的 ControlMaster 会按 `ControlPersist` 自行退出。
- **网络共享**：只对读取代理环境变量的工具生效；`socks5h` 在 `http_proxy` 中被 curl、Go、Python requests（需 PySocks）等支持，但并非所有工具都支持。`shell_exports` 适用于 sh/bash/zsh/fish ≥ 3.0，不支持 csh。服务器 `AllowTcpForwarding no` 或远端端口被占用时转发会失败（只有警告）。
- 未识别不带 scheme 的 `localhost:8080`。
