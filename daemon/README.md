# Retty 会话与文件 daemon

本包是根 workspace 的成员。本机 GUI 通过 `retty --daemon` 在后台启动服务，远端使用独立程序 `~/.retty/remote/daemon`。关闭窗口不再结束 shell，重新打开时按 `state.json` 里保存的会话 ID 找回原来的 shell，可以看到断开期间的输出并继续输入。相关设计见[产品与技术设计](../docs/design.md)第 5、11、12 节。

## 模块

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 公开接口、默认 socket 路径、`run_service`（原生双进程服务）和 `run_blocking`（单进程嵌入）。默认路径优先用 `$XDG_RUNTIME_DIR/retty/daemon.sock`，其次用 `$HOME/.retty/daemon.sock`。 |
| `build.rs` | 对 daemon 源码、清单和 workspace 锁文件生成跨架构一致的构建指纹，让同版本代码变化也能触发升级。 |
| `src/main.rs` | 独立进程入口，支持 `--socket`、`--ensure`、`--version` 和文件命令。 |
| `src/queries.rs` | 根据 PTY 状态生成设备、光标、键盘、颜色和模式回复，管理同步刷新超时。 |
| `src/hyperlinks.rs` | 记录 OSC 8 对应的屏幕单元格，限制链接数量和内存，并在重绘后核验内容。 |
| `src/holder.rs` | 启动或重连私有 PTY 服务，验证协议并转发有序控制请求。 |
| `src/flow_control.rs` | 根据链路时延和接收速度为数据通道分配发送额度，限制 SSH 中等待发送的文件数据。 |
| `src/program.rs` | 接收程序主动报告的 OSC 7501 状态，合并子任务信号。 |
| `src/cache.rs` | 管理临时粘贴、桌面发来的文件、入站暂存和路径校验。 |
| `src/cli.rs` | 两个可执行文件共用的 `send`、`inbox`、`outbox`、`cancel`、`cache put` 命令和 JSON 输出。 |
| `src/transfer.rs` | 私有磁盘发件队列、限额、摘要、变化通知和可续传的二进制流。 |
| `src/protocol.rs` | 消息类型、编解码、长度限制、协议版本和画面快照解析。含协议单元测试。 |
| `src/session.rs` | 用 `portable-pty` 启动 shell，用 `vt100` 解析输出，回滚历史上限 4000 行；`process_cwd` 读取进程当前目录。含进程内测试。 |
| `src/events.rs` | `vt100` 回调：窗口标题、OSC 7 当前目录、OSC 52 剪贴板、响铃计数，以及百分号解码和 base64 解码。含单元测试。 |
| `src/server.rs` | tokio Unix socket 服务：会话表、请求分发、画面订阅与节流、`shutdown`、信号处理。 |
| `src/client.rs` | 阻塞式客户端，只依赖 `std`，GUI 可在普通线程中调用。 |
| `tests/acceptance.rs` | 启动独立 daemon 进程，用临时目录隔离 socket，覆盖下文验收场景。 |

## 公开接口

```rust
pub use client::{AttachOptions, Attachment, Client, FileSubscription, ShutdownHandle};
pub use transfer::{Transfer, TransferId, MAX_FILE_SIZE};
pub use protocol::{DaemonInfo, Frame, SessionId, SessionInfo, Size, Status, TextRange};
pub use server::serve;          // async fn serve(path: &Path) -> io::Result<()>
pub use session::CreateSpec;    // { cwd, size, shell, args, env }，实现 Default/Clone/Debug
pub const PROTOCOL_VERSION: u32; // 当前为 18
pub fn build_id() -> &'static str; // "0.1.0+protocol.9+<64 个十六进制字符>"
pub fn process_cwd(pid: u32) -> Option<PathBuf>;
pub fn socket_path() -> io::Result<PathBuf>;
pub fn run_blocking(path: &Path) -> io::Result<()>;

pub struct DaemonInfo { pub protocol: u32, pub build: String, pub pid: u32, pub sessions: usize }
pub struct AttachOptions { pub min_interval: Duration } // Default 为 16 ms

impl Client {
    pub fn connect(path: &Path) -> io::Result<Client>;
    pub fn retire(&mut self) -> io::Result<()>;
    pub fn busy(&mut self, id: SessionId) -> io::Result<bool>;
    pub fn observe(path: &Path, id: SessionId) -> io::Result<Attachment>;
    pub fn hello(&mut self) -> io::Result<DaemonInfo>;
    pub fn shutdown(&mut self, force: bool) -> io::Result<()>;
    pub fn list(&mut self) -> io::Result<Vec<SessionInfo>>;
    pub fn create(&mut self, spec: CreateSpec) -> io::Result<SessionInfo>;
    pub fn input(&mut self, id: SessionId, bytes: &[u8]) -> io::Result<()>;
    pub fn resize(&mut self, id: SessionId, size: Size) -> io::Result<()>;
    pub fn snapshot(&mut self, id: SessionId, offset: usize) -> io::Result<Frame>;
    pub fn history(&mut self, id: SessionId, range: Option<TextRange>) -> io::Result<Vec<String>>;
    pub fn clear_history(&mut self, id: SessionId) -> io::Result<()>;
    pub fn close(&mut self, id: SessionId) -> io::Result<()>;
    pub fn outbox(&mut self) -> io::Result<Vec<Transfer>>;
    pub fn subscribe_files(path: &Path) -> io::Result<FileSubscription>;
    pub fn send_file(path: &Path, name: String, file: &mut File) -> io::Result<Transfer>;
    pub fn fetch_file(path: &Path, expected: &Transfer, offset: u64, write: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>;
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle>;
    pub fn download(self, expected: &Transfer, offset: u64, write: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>;
    pub fn received(&mut self, item: &Transfer) -> io::Result<()>;
    pub fn attach(path: &Path, id: SessionId) -> io::Result<Attachment>;
    pub fn attach_with(path: &Path, id: SessionId, options: AttachOptions) -> io::Result<Attachment>;
}
impl FileSubscription {
    pub fn recv(&mut self) -> io::Result<Vec<Transfer>>;
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle>;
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

`Frame` 包含会话信息、`offset`、`history_rows`、`alternate_screen`、窗口标题 `title`（OSC 0/2）、`application_cursor`、`bracketed_paste`、`vt`、`cwd`、`clipboard`、`bell` 和可选的 `program`。`vt` 是 `vt100` 的 `state_formatted()` 输出，送入一个 `session.size` 大小的新 `vt100::Parser` 即可还原可见画面，包括颜色、属性、光标位置与可见性和输入模式。`Frame::screen()` 直接返回还原后的 `vt100::Screen`。

- `Frame.cwd`：最近一次 OSC 7（`ESC ] 7 ; file://host/path BEL`）报告的目录，路径经过百分号解码，主机名忽略。
- `Frame.clipboard`：最近一次 OSC 52 剪贴板写入，形如 `(序号, 文本)`。序号从 1 开始逐次递增，GUI 每个序号只复制一次。base64 解码后超过 1 MiB 的写入被忽略，因为每帧都会重复携带最近一次的内容。读取剪贴板（`?`）不处理。
- 协议 6 增加可选的 `Frame.program`，包含序号和当前优先级最高的程序状态。协议 4、5 的帧缺少该字段时客户端仍可挂接。每个终端最多维护 64 条状态，识别 `working`、`done`、`blocked`、`error`、`idle` 和 `clear`。支持 OSC 7501 查询。应用只接收状态，忽略程序给出的标题和消息。OSC 133 的新提示符清除工作和阻塞状态。
- `Frame.bell`：会话启动以来的响铃（转义序列之外的 BEL）次数，GUI 比较前后两帧即可得知是否新响铃。
- `SessionInfo.cwd`：收到过 OSC 7 时为该目录，否则为 shell 进程的当前目录（Linux 读 `/proc/<pid>/cwd`，macOS 运行 `lsof -a -p <pid> -d cwd -Fn`）。进程目录只在 `create`（即启动目录）、`list`、`snapshot` 和挂接首帧时刷新，后续流式帧沿用上次的值，因为 `lsof` 较慢。shell 已退出时保留最后的值，无法获取时为 `None`。

## 协议

协议 16 为注册记录增加可选的 `agent_session_id` 和 daemon 分配的 `binding_id`，支持恢复同一对话及分页读取早期回复。接管、写入和退出规则见[会话与草稿本](../docs/design.md#76-agent-会话与草稿本)。

协议 9 为创建会话增加可选的 `colors`，通过 `palette` 更新后续查询所用的颜色。数组依次包含前景、背景、光标和 16 个 ANSI 色值，均为 RGB 整数。历史查询可选 `logical`，默认仍按物理行返回。旧 PTY 进程继续存活期间跳过这些扩展。见[终端兼容性](../docs/terminal-compatibility.md)。

协议 9 的可选字段 `Frame.shell` 保存 OSC 133 命令边界与退出码，`Frame.pictures` 保存位图位置及像素。每次挂接的首帧和独立快照都携带完整像素。同一订阅中仍可见的位图通过序号复用，客户端在合并显示帧之前补齐像素。GUI 将挂接首帧中的剪贴板序号作为基准，避免重连时再次写入。

协议 8 在 `Frame` 中增加可选的 `links` 字段，用于保留 OSC 8 的 HTTP(S) 地址、可见行号和列区间。旧版本缺少此字段时，客户端仍可从显示文本中识别普通网址。

每条控制消息是 1 字节帧格式版本号（JSON 为 1，二进制 `Input` 帧为 `0x82`）、4 字节大端长度和消息体。接收端先检查版本和长度再读取消息体：JSON 请求上限 300 KiB，二进制 `Input` 为 16 字节 `SessionId` + 最多 64 KiB 原始字节，响应上限 16 MiB。消息层面的兼容性由 `hello` 返回的协议版本（`PROTOCOL_VERSION`，当前为 18）表示，与帧格式版本号无关。新增字段都带默认值，新客户端可以解析旧 daemon 的 `frame` 和会话信息。

协议 18 新增 `observe { id, delta: true }` 增量行级 VT 差分帧（`Frame.incremental = true` 时省略未变化的 OSC 52 `clipboard` 载荷）、二进制 `Input` 帧（`0x82`），以及 `pty-holder` 零拷贝透传转发。

| 请求（`op` 字段） | 响应 |
| --- | --- |
| `hello` | `hello { protocol, build, pid, sessions }` |
| `shutdown { force }` | `ack` 后 daemon 退出；有运行中的会话且未强制时返回 `busy` 错误 |
| `retire` | 仅退出核心进程，保留 PTY 进程。活跃文件传输或嵌入模式下返回忙碌 |
| `inspect { id }` | `busy` 表示是否可能有前台任务，用于关闭确认 |
| `observe { id }` | 只读完整画面流，最多两帧等待接收确认 |
| `credit` | 仅用于 observe，每接收一帧归还一个额度 |
| `list` | `sessions`：会话列表，含已退出但未关闭的会话 |
| `create { cwd, size, shell, args, env, colors? }` | `created`：新会话信息 |
| `attach { id, interval_ms? }` | 连接转为画面流，持续发送 `frame`，直到 shell 退出或会话关闭。`interval_ms` 省略时为 16 |
| `interval { ms }` | 仅用于挂接连接，调整帧间隔，无响应；在控制连接上返回 `invalid_input` |
| `input { id, bytes }` | `ack` |
| `resize { id, size }` | `ack` |
| `snapshot { id, offset }` | `frame` |
| `palette { id, colors }` | `ack`。更新当前会话的主题。 |
| `history { id, range, logical? }` | `lines`。按显示顺序返回历史和当前画面，范围可省略。端点含首尾，使用绝对行号和单元格列号，均从 0 开始。 |
| `clear_history { id }` | `ack`。清空回滚历史，不重启 Shell。 |
| `close { id }` | `ack` |
| `offer { name, bytes }` | 服务端预留容量并回复 `ack`。发送端写入恰好 `bytes` 个二进制字节，服务端落盘后返回 `queued` 和文件元数据。 |
| `outbox { watch }` | 返回 `files` 列表。开启 `watch` 后，连接保留，队列变动会推送新的列表。 |
| `fetch { id, offset, paced? }` | 返回 `queued` 和元数据，随后传输从 `offset` 到文件末尾的字节。设置 `paced` 时按接收端授予的字节数发送。 |
| `received { id, sha256 }` | 摘要匹配时移除队列副本并返回 `ack`。重复确认已经移除的 ID 仍返回 `ack`。 |

任何请求失败时返回 `error { code, message }`，`code` 为 `not_found`、`invalid_input`、`invalid_data`、`broken_pipe`、`busy` 或 `other`。桌面控制连接可按顺序发送最多四个尚未确认的请求，响应与请求保持相同顺序，JSON 无法解析时返回错误并保留连接，版本或长度不合法时断开连接。挂接连接上客户端只能发送 `interval`，EOF 或其他任何消息都会结束订阅。

### 文件交付约定

发送端打开一个普通文件并提交单个文件名和长度。服务端按 ID 存储快照，接收端只能按 ID 请求已排队的文件。两端都校验名称、类型和大小。入口拒绝路径分隔符、控制字符、双向覆盖字符、`.` 和 `..`。单文件最大 4 GiB，进行中的上传也计入总共 8 GiB 和 256 项的限额。

`offer` 和 `fetch` 各占用独立连接。仅元数据使用 JSON，文件分块传递。协议 5 在剩余数据超过 128 KiB 时启用流量控制，桌面先确认元数据，再按 4 字节大端无符号整数授予发送字节数。每次授予的数量必须大于零，且不超过 2 MiB 与剩余长度。桌面每读完 16 KiB 检查可用额度，按实测接收速度乘以往返时间加 15 ms 的结果调整窗口。初始窗口 128 KiB，范围 32 KiB 至 2 MiB。小文件和兼容协议 4 的连接省略 `paced`，直接传输约定的长度。接收端检查返回的 `id`、`sha256`、`bytes`、`name` 和 `created_at`。暂停时单独关闭当前文件的数据连接，保留临时文件和暂停标记。恢复时先计算已有片段的摘要，再接续剩余字节。校验失败清空临时文件，保留队列副本。接收完成后在同一文件系统内通过硬链接发布文件，避免覆盖已有目标。桌面写入收据后发回确认。确认通道暂时中断时会短暂退避再重试。补发确认前会重新检查本地文件内容，重启桌面后的未确认文件也会经过同样的检查。

队列位于 socket 路径追加 `.outbox` 的目录，文件目录使用 `0700` 权限，文件使用 `0600`。在支持查询卷空间的文件系统上，接收前会按进行中的上传预留容量，并保留 16 MiB 可用空间。服务器默认在持久化的用户主目录，重启后 daemon 可读取队列。本机若使用 `XDG_RUNTIME_DIR`，系统清理运行目录时也会清掉本机待发队列。删除桌面收件副本不影响原始文件。对同一账号拥有完整访问权的进程也可以操作该账号的 daemon。

托管 PTY 继承 `RETTY_SOCKET` 和 `RETTY_CLI`。远程部署只为托管会话把 `~/.retty/remote/bin` 放到 PATH 前面。独立进程可以执行 `~/.retty/remote/daemon send --json -- FILE`，未指定 socket 时按需启动已部署的服务。命令行示例和自动接收策略见[使用说明](../README.md)。

### 桌面发送与临时粘贴

`retty inbox --json` 列出本账号 `~/.retty/inbox/<id>/` 下已发布的文件，包括 `path`、`id`、`bytes` 和 `received_at`。它与等待桌面接收的 `retty outbox` 方向相反。收件人自行移走或删除持久副本。

`retty cache put --json --name clipboard.png < FILE` 从标准输入缓存一份文件，返回绝对路径的 JSON 字符串。`~/.retty/cache/` 限制为 8 GiB。新缓存写入时清理超过 24 小时的条目。每个文件最多 4 GiB，文件名沿用 `send` 的校验。目录权限为 `0700`，文件为 `0600`。

桌面发件使用同一可执行文件的暂存与提交操作。rsync 和 scp 只写入新建的 UUID 目录，原始文件名在校验后恢复。远端核对 SHA-256，再将文件发布到目标目录。SSH 标准输入备用通道也执行完整校验。缓存写入和收件列表由已部署的 CLI 在对应账号下完成，无需为它们重启旧会话进程或新增监听端口。

## 运行时行为

原生程序的公共 socket 由核心进程监听，文件队列也由它管理。单独的 PTY 进程监听同目录的 `.h` 私有 socket，持有 Shell、解析器和历史。核心因崩溃退出或收到 `retire` 后，新核心可以重用原 PTY 进程。有活跃会话时，仅在协议版本相同时主动替换核心。已有 PTY 进程的代码在会话存续期间保留，下次空闲启动时才能替换。显式停服、主机重启和 PTY 进程本身退出会结束原进程。库的 `serve` 和 `run_blocking` 仍支持单进程运行。

- **会话。**无人挂接时仍持续读取并解析输出。每批输出、尺寸变化和状态变化都会递增 `revision`。专用线程等待子进程退出并回收，记录退出码或信号。已退出的会话保留在列表中，最终画面仍可通过 `snapshot` 查询，直到 `close`。
- **socket。** 运行目录不存在时以 0700 创建，已存在的目录不修改权限。通过相邻的 `.lock` 串行化启动。绑定后先将 socket 设为 0600，再开始监听，并通过 `peer_cred` 丢弃其他用户的连接。路径上已有可连接的 socket 时返回 `AddrInUse`，即另一个 daemon 正在运行。遗留的 socket 会被删除后重新绑定。路径上是普通文件时报错，不删除。
- **背压。** 每个订阅只通过 `tokio::sync::watch` 得知“画面已变化”，发送时才生成最新画面，不会为慢客户端积压帧。输入写入在阻塞线程中进行，只影响发出请求的连接。
- **持续刷屏。** 输出按 8 KiB 分段解析，每段之间若有请求或订阅在等待读取画面，解析线程最多让出 5 ms。否则 `Mutex` 不公平，`yes` 之类的程序会让画面和快照卡住数百毫秒以上。
- **信号与退出。** 忽略 SIGHUP，关闭启动它的终端不会结束 daemon。收到 SIGTERM、SIGINT 或被接受的 `shutdown` 时，关闭监听并向所有会话发送 SIGHUP，最多等待 2 秒，仍未退出的发送 SIGKILL，然后正常退出。非强制停服会在文件传输期间返回忙碌。强制停服会一并关闭数据连接，释放仍在等待数据的工作线程。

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

另有测试覆盖重复启动、遗留 socket、socket 权限、SIGHUP 与 SIGTERM、慢订阅、跨屏历史查询、Vim 备用屏幕、收件协议和 CLI。Vim 用例需要系统可执行 `vim`，缺少程序时会跳过该项检查。

- `hello_and_shutdown`：`hello` 的协议版本、构建标识、进程号和会话数；有运行中的 shell 时 `shutdown(false)` 返回 `ResourceBusy`，shell 退出后可正常关闭；`shutdown(true)` 结束运行中的 shell 和订阅，进程退出且 socket 被删除；在同一路径重启后 `list` 为空，旧 ID 返回 `NotFound`。
- `attach_interval_throttles_frames`：`yes` 持续刷屏时，500 ms 间隔在 2 秒内最多 5 帧；用 `ShutdownHandle::set_interval` 改为 16 ms 后 1 秒内至少 10 帧，再改回 500 ms 后重新降频。
- `cwd_clipboard_and_bell_reach_frames`：`process_cwd` 和 `list` 返回 shell 的启动目录（比较规范化路径，macOS 上 `/tmp` 即 `/private/tmp`），`cd /` 后 `list` 随之更新；`printf '\033]7;file://host/tmp/a%%20b\007'` 使 `Frame.cwd` 和 `SessionInfo.cwd` 为 `/tmp/a b`；OSC 52 得到 `(1, "hello world")`；三个 BEL 使 `bell` 为 3。

## 远程托管

桌面端先通过 SSH Unix socket 转发读取远端 daemon 的构建与协议状态，再按服务器的系统和架构选择载荷。`scripts/bundle.sh` 会把本次构建的 Linux x86_64 与 ARM64 静态程序直接内嵌进桌面端，因此单独复制 `retty` 也能部署；相邻目录和 `RETTY_DAEMON_DIR` 中的显式载荷仍可覆盖或补充内嵌版本。需要安装或更新时，通过同一 OpenSSH 主连接将程序上传到 `~/.retty/remote/daemon`，比较 SHA-256，校验上传内容的摘要与 `--version`，然后原子替换文件。远端客户端经转发访问同一套协议，服务端无需监听 TCP。每台设备共享一个 SSH 主连接，每个终端单独订阅画面并发送输入。

`retty-daemon --ensure /absolute/path/daemon.sock` 会协调已有 daemon，或在独立进程组中启动新实例，等 `hello` 确认新构建后返回。构建标识包含版本、协议和源码指纹；同版本的代码变化也能触发升级。当前构建直接复用；旧构建空闲时安全停止并重启；兼容旧构建仍有活跃会话或文件传输时，保留旧进程并在后续连接继续协调。协议 1 不认识 `hello` 时，也允许在 `shutdown(false)` 确认安全后升级。不兼容且繁忙的服务会报错，不会强制结束正在运行的程序。关闭标签与关闭窗口的语义不同，前者发出 `close`，后者只结束订阅。

`scripts/test-ssh.sh` 在回环地址启动临时 OpenSSH 服务，实际验证状态探测、上传、版本与摘要校验、双向转发、会话恢复和进程重建。默认用仅修改构建指纹的副本模拟旧 daemon，验证活跃会话保留与空闲后的自动升级；也可用 `RETTY_TEST_DAEMON_PREVIOUS` 指定旧构建，或用 `RETTY_TEST_DAEMON_V4` 覆盖协议 4。要验收打包后的 daemon，可以将 `RETTY_TEST_DAEMON_BIN` 设为服务端可执行文件的绝对路径，跨架构时另设 `RETTY_TEST_RUNNER` 为模拟器路径，再运行 `cargo test --locked -p retty-daemon --test acceptance -- --test-threads=1`。这些变量仅用于测试代码。
