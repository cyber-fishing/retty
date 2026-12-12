# Retty 本地 daemon

**daemon 已可编译、运行并通过首个端到端验收场景，GUI 已经接入。** 本包是根 workspace 的成员，GUI 通过 `retty --daemon` 在后台拉起它。关闭窗口不再结束 shell，重新打开时按 `state.json` 里保存的会话 ID 找回原来的 shell，可以看到断开期间的输出并继续输入。相关设计见[产品与技术设计](../docs/design.md)第 5、11、12 节。

## 模块

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 公开接口、默认 socket 路径、`run_blocking`（供 `retty --daemon` 使用）。默认路径优先用 `$XDG_RUNTIME_DIR/retty/daemon.sock`，其次用 `$HOME/.retty/daemon.sock`。 |
| `src/main.rs` | 独立前台进程入口，解析 `--socket` 和 `--help`，调用 `run_blocking`。 |
| `src/protocol.rs` | 消息类型、编解码、长度限制、协议版本和画面快照解析。含协议单元测试。 |
| `src/session.rs` | 用 `portable-pty` 启动 shell，用 `vt100` 解析输出，回滚历史上限 4000 行；`process_cwd` 读取进程当前目录。含进程内测试。 |
| `src/events.rs` | `vt100` 回调：窗口标题、OSC 7 当前目录、OSC 52 剪贴板、响铃计数，以及百分号解码和 base64 解码。含单元测试。 |
| `src/server.rs` | tokio Unix socket 服务：会话表、请求分发、画面订阅与节流、`shutdown`、信号处理。 |
| `src/client.rs` | 阻塞式客户端，只依赖 `std`，GUI 可在普通线程中调用。 |
| `tests/acceptance.rs` | 启动独立 daemon 进程，用临时目录隔离 socket，覆盖下文验收场景。 |

## 公开接口

```rust
pub use client::{AttachOptions, Attachment, Client, ShutdownHandle};
pub use protocol::{DaemonInfo, Frame, SessionId, SessionInfo, Size, Status};
pub use server::serve;          // async fn serve(path: &Path) -> io::Result<()>
pub use session::CreateSpec;    // { cwd, size, shell, args, env }，实现 Default/Clone/Debug
pub const PROTOCOL_VERSION: u32; // 当前为 2
pub fn build_id() -> &'static str; // 例如 "0.1.0+protocol.2"
pub fn process_cwd(pid: u32) -> Option<PathBuf>;
pub fn socket_path() -> io::Result<PathBuf>;
pub fn run_blocking(path: &Path) -> io::Result<()>;

pub struct DaemonInfo { pub protocol: u32, pub build: String, pub pid: u32, pub sessions: usize }
pub struct AttachOptions { pub min_interval: Duration } // Default 为 16 ms

impl Client {
    pub fn connect(path: &Path) -> io::Result<Client>;
    pub fn hello(&mut self) -> io::Result<DaemonInfo>;
    pub fn shutdown(&mut self, force: bool) -> io::Result<()>;
    pub fn list(&mut self) -> io::Result<Vec<SessionInfo>>;
    pub fn create(&mut self, spec: CreateSpec) -> io::Result<SessionInfo>;
    pub fn input(&mut self, id: SessionId, bytes: &[u8]) -> io::Result<()>;
    pub fn resize(&mut self, id: SessionId, size: Size) -> io::Result<()>;
    pub fn snapshot(&mut self, id: SessionId, offset: usize) -> io::Result<Frame>;
    pub fn close(&mut self, id: SessionId) -> io::Result<()>;
    pub fn attach(path: &Path, id: SessionId) -> io::Result<Attachment>;
    pub fn attach_with(path: &Path, id: SessionId, options: AttachOptions) -> io::Result<Attachment>;
}
impl Attachment {
    pub fn id(&self) -> SessionId;
    pub fn recv(&mut self) -> io::Result<Frame>;
    pub fn set_interval(&mut self, interval: Duration) -> io::Result<()>;
    pub fn shutdown(&self) -> io::Result<()>;
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle>; // 供其他线程打断阻塞中的 recv
}
impl ShutdownHandle {
    pub fn shutdown(&self) -> io::Result<()>;
    pub fn set_interval(&self, interval: Duration) -> io::Result<()>; // recv 阻塞时从其他线程调整帧间隔
}
```

- `hello` 返回协议版本、构建标识、daemon 进程号和会话数（含已退出未关闭的会话）。协议 2 之前的 daemon 不认识 `hello`，会返回错误，GUI 应把任何错误视为不兼容。`build_id` 由包版本和 `PROTOCOL_VERSION` 拼成，修改协议消息时必须递增 `PROTOCOL_VERSION`。
- `shutdown(false)` 在仍有运行中的 shell 时返回 `ResourceBusy`，不做任何改动；没有运行中的 shell（已退出的会话不算）或 `force` 为真时，daemon 先回复 `ack`，再删除 socket、结束所有会话（SIGHUP，2 秒后仍未退出则 SIGKILL）并退出进程。

- `create` 未指定程序时依次用 `$SHELL`、`/bin/sh`，未指定目录时用 `$HOME`。子进程继承 daemon 的环境，并设置 `TERM=xterm-256color`、`COLORTERM=truecolor` 和 `env` 中的变量。`args` 原样传给程序，例如 `ssh -tt host`。
- `input` 按 64 KiB 分块发送。出错时不自动重发，避免重复执行命令。
- `snapshot` 的 `offset` 是向上翻的回滚行数，返回的 `Frame.offset` 是截断到实际历史长度后的值。
- `close` 先向 shell 进程组发送 SIGHUP，2 秒后若仍未退出再发送 SIGKILL，并从会话表中删除。
- `attach` 使用独立连接。首帧是完整快照，之后每次画面变化发送最新画面，两帧间隔至少 `min_interval`（`attach` 为 16 ms，约 60 帧每秒），中间画面会被合并。shell 退出后发送一帧 `Status::Exited` 再关闭连接，随后 `recv` 返回 `UnexpectedEof`。会话被 `close` 时直接关闭连接。未知 ID 返回 `NotFound`，GUI 应提示会话已丢失。丢弃 `Attachment` 只释放订阅，不影响会话。
- `attach_with` 用于后台终端低频同步，daemon 把间隔限制在 16 ms 到 5 s 之间。`set_interval` 在同一连接上发送 `interval` 消息，立即生效，无需重新挂接；旧版 daemon 收到任何客户端数据都会结束订阅，此时可重新挂接。
- 会话只存在于 daemon 进程内。daemon 重启（包括 `shutdown`、SIGTERM 或崩溃）后 `list` 为空，旧 ID 的 `attach`、`snapshot` 和 `close` 返回 `NotFound`。
- 服务端错误映射为 `io::ErrorKind`：未知会话为 `NotFound`，尺寸越界或输入块过大为 `InvalidInput`，消息无法解析为 `InvalidData`，向已退出会话输入为 `BrokenPipe`，`shutdown` 被运行中的会话拒绝为 `ResourceBusy`，其余为 `Other`。

`Frame` 包含会话信息、`offset`、`history_rows`、`alternate_screen`、窗口标题 `title`（OSC 0/2）、`application_cursor`、`bracketed_paste`、`vt`、`cwd`、`clipboard` 和 `bell`。`vt` 是 `vt100` 的 `state_formatted()` 输出，送入一个 `session.size` 大小的新 `vt100::Parser` 即可还原可见画面，包括颜色、属性、光标位置与可见性和输入模式。`Frame::screen()` 直接返回还原后的 `vt100::Screen`。

- `Frame.cwd`：最近一次 OSC 7（`ESC ] 7 ; file://host/path BEL`）报告的目录，路径经过百分号解码，主机名忽略。
- `Frame.clipboard`：最近一次 OSC 52 剪贴板写入，形如 `(序号, 文本)`。序号从 1 开始逐次递增，GUI 每个序号只复制一次。base64 解码后超过 1 MiB 的写入被忽略，因为每帧都会重复携带最近一次的内容。读取剪贴板（`?`）不处理。
- `Frame.bell`：会话启动以来的响铃（转义序列之外的 BEL）次数，GUI 比较前后两帧即可得知是否新响铃。
- `SessionInfo.cwd`：收到过 OSC 7 时为该目录，否则为 shell 进程的当前目录（Linux 读 `/proc/<pid>/cwd`，macOS 运行 `lsof -a -p <pid> -d cwd -Fn`）。进程目录只在 `create`（即启动目录）、`list`、`snapshot` 和挂接首帧时刷新，后续流式帧沿用上次的值，因为 `lsof` 较慢。shell 已退出时保留最后的值，无法获取时为 `None`。

## 协议

每条消息是 1 字节帧格式版本号（当前为 1）、4 字节大端长度和 UTF-8 JSON 消息体。接收端先检查版本和长度再读取消息体：请求上限 300 KiB，响应上限 16 MiB，单个 `Input` 上限 64 KiB。消息层面的兼容性由 `hello` 返回的协议版本（`PROTOCOL_VERSION`，当前为 2）表示，与帧格式版本号无关。新增字段都带默认值，新客户端可以解析旧 daemon 的 `frame` 和会话信息。

| 请求（`op` 字段） | 响应 |
| --- | --- |
| `hello` | `hello { protocol, build, pid, sessions }` |
| `shutdown { force }` | `ack` 后 daemon 退出；有运行中的会话且未强制时返回 `busy` 错误 |
| `list` | `sessions`：会话列表，含已退出但未关闭的会话 |
| `create { cwd, size, shell, args, env }` | `created`：新会话信息 |
| `attach { id, interval_ms? }` | 连接转为画面流，持续发送 `frame`，直到 shell 退出或会话关闭。`interval_ms` 省略时为 16 |
| `interval { ms }` | 仅用于挂接连接，调整帧间隔，无响应；在控制连接上返回 `invalid_input` |
| `input { id, bytes }` | `ack` |
| `resize { id, size }` | `ack` |
| `snapshot { id, offset }` | `frame` |
| `close { id }` | `ack` |

任何请求失败时返回 `error { code, message }`，`code` 为 `not_found`、`invalid_input`、`invalid_data`、`broken_pipe`、`busy` 或 `other`。控制连接按顺序一问一答，JSON 无法解析时返回错误并保留连接，版本或长度不合法时断开连接。挂接连接上客户端只能发送 `interval`，EOF 或其他任何消息都会结束订阅。

## 运行时行为

- **会话。** daemon 持有 PTY 和解析状态。无人挂接时仍持续读取并解析输出。每批输出、尺寸变化和状态变化都会递增 `revision`。专用线程等待子进程退出并回收，记录退出码或信号。已退出的会话保留在列表中，最终画面仍可通过 `snapshot` 查询，直到 `close`。
- **socket。** 运行目录不存在时以 0700 创建，已存在的目录不修改权限。socket 设为 0600，并通过 `peer_cred` 丢弃其他用户的连接。路径上已有可连接的 socket 时返回 `AddrInUse`，即另一个 daemon 正在运行。遗留的 socket 会被删除后重新绑定。路径上是普通文件时报错，不删除。
- **背压。** 每个订阅只通过 `tokio::sync::watch` 得知“画面已变化”，发送时才生成最新画面，不会为慢客户端积压帧。输入写入在阻塞线程中进行，只影响发出请求的连接。
- **持续刷屏。** 输出按 8 KiB 分段解析，每段之间若有请求或订阅在等待读取画面，解析线程最多让出 5 ms。否则 `Mutex` 不公平，`yes` 之类的程序会让画面和快照卡住数百毫秒以上。
- **信号与退出。** 忽略 SIGHUP，关闭启动它的终端不会结束 daemon。收到 SIGTERM、SIGINT 或被接受的 `shutdown` 时，先删除 socket，再向所有会话发送 SIGHUP，最多等待 2 秒，仍未退出的发送 SIGKILL，然后正常退出。

## 运行与测试

在仓库根目录运行：

```sh
cargo run --manifest-path daemon/Cargo.toml -- --socket /tmp/retty-test/daemon.sock
cargo check --manifest-path daemon/Cargo.toml --locked
cargo test --manifest-path daemon/Cargo.toml --locked
cargo clippy --manifest-path daemon/Cargo.toml --all-targets --locked -- -D warnings
```

本包是根 workspace 的成员，锁文件位于仓库根目录。根项目的 `closing_the_window_keeps_daemon_terminals_and_reopening_reattaches_them` 测试在进程内启动 daemon，从 GUI 状态层验证关闭窗口后重新挂接。

## 首个端到端验收场景

`tests/acceptance.rs` 用 `/bin/sh` 和简单的 `PS1` 隔离用户配置，等待条件最多 10 秒。

- 客户端 A 创建 shell，记录会话 UUID 和 PID，设置 `X=41` 并安排 `(sleep 1; echo DELAYED_$((20+1)))&`，随后断开所有连接。
- 客户端 B 重新连接，确认 UUID、PID 未变，挂接后的首帧包含 `DELAYED_21`。再执行 `echo R_$((X+1))` 并等待独立的结果 `R_42`，命令回显中只有表达式，不会误判。
- 调整为 33 行 101 列，`stty size` 输出 `33 101`。
- 创建第二个会话后在第一个会话执行 `exit 7`。订阅收到 `Exited { code: 7 }` 的最终帧后结束，PID 已回收，列表和快照仍可查询，第二个会话仍可输入。关闭两个会话后列表为空，旧 ID 返回 `NotFound`。

另有测试覆盖重复启动、遗留 socket、socket 权限、SIGHUP 与 SIGTERM，以及慢订阅不阻塞输出读取。

- `hello_and_shutdown`：`hello` 的协议版本、构建标识、进程号和会话数；有运行中的 shell 时 `shutdown(false)` 返回 `ResourceBusy`，shell 退出后可正常关闭；`shutdown(true)` 结束运行中的 shell 和订阅，进程退出且 socket 被删除；在同一路径重启后 `list` 为空，旧 ID 返回 `NotFound`。
- `attach_interval_throttles_frames`：`yes` 持续刷屏时，500 ms 间隔在 2 秒内最多 5 帧；用 `ShutdownHandle::set_interval` 改为 16 ms 后 1 秒内至少 10 帧，再改回 500 ms 后重新降频。
- `cwd_clipboard_and_bell_reach_frames`：`process_cwd` 和 `list` 返回 shell 的启动目录（比较规范化路径，macOS 上 `/tmp` 即 `/private/tmp`），`cd /` 后 `list` 随之更新；`printf '\033]7;file://host/tmp/a%%20b\007'` 使 `Frame.cwd` 和 `SessionInfo.cwd` 为 `/tmp/a b`；OSC 52 得到 `(1, "hello world")`；三个 BEL 使 `bell` 为 3。

## 后续工作

1. **GUI 接入（已完成）。** `retty --daemon` 调用 `run_blocking`。GUI 启动时连接 daemon，连不上就拉起它，并通过 `src/remote.rs` 使用 `Client` 和 `Attachment`。各工作页的会话 ID 保存在 `state.json`。找不到会话时，标签显示“daemon 中已找不到该会话”。
2. **增量与按需历史。** 目前每帧都是完整可见画面。后台终端可用 `attach_with` 低频同步；`state_diff` 增量和分批加载历史留待测量后决定。
3. **SSH 传输和跨 daemon 重启的环境重建。** SSH Machine 的终端目前以 `ssh -tt …` 作为 daemon 会话中的程序运行，复用 OpenSSH ControlMaster。远程 daemon 和跨 daemon 重启后的环境重建尚未开始。
4. **版本兼容。** 升级 Retty 后，旧版 daemon 仍会继续运行。daemon 已提供 `hello`（协议版本和构建标识）和 `shutdown`：GUI 可在版本不一致时请求 `shutdown(false)`，被拒绝时提示用户保存工作后再强制重启。
