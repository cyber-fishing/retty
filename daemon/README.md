# Retty 本地 daemon 开发交接

2026 年 12 月 13 日暂停开发。**当前只有独立 Rust 包和 IPC 协议草案，daemon 尚不能编译或运行。** GUI 仍自行持有本地 PTY，关闭窗口后还不能通过 daemon 找回原来的 shell。

首个目标是让用户关掉客户端，稍后再打开时能回到同一个 shell，看到断开期间的输出并继续输入。相关设计见[产品与技术设计](../docs/design.md)第 5、11、12 节。

## 已写入的内容

| 文件 | 当前进度 |
| --- | --- |
| `Cargo.toml`、`Cargo.lock` | 独立的 `retty-daemon` 包。已离线生成锁文件并确认本机目标依赖可用。尚未加入根包的构建或测试。 |
| `src/main.rs` | Unix 前台进程入口草案，解析 `--socket` 和 `--help`。调用的 `serve` 尚未实现。 |
| `src/lib.rs` | 预留 `Client`、`Attachment` 和 `serve` 接口。默认 socket 路径优先用 `$XDG_RUNTIME_DIR/retty/daemon.sock`，其次用 `$HOME/.retty/daemon.sock`。目前只计算路径。 |
| `src/protocol.rs` | 定义会话 UUID、启动目录、PTY 尺寸、退出状态、画面版本和 VT 快照。已有消息编解码、长度检查和快照解析代码，尚未验证。 |

协议草案使用 1 字节版本号、4 字节大端长度和 JSON 消息体。已定义 `List`、`Create`、`Attach`、`Input`、`Resize`、`Snapshot`、`Close` 七种请求。服务端还没有处理这些请求，输入长度上限也需要在接收端落实。

`src/lib.rs` 引用的 `session.rs`、`server.rs`、`client.rs` 均未创建。`tests/` 为空，尚未运行 daemon 的构建或测试。根项目的 GUI 测试不覆盖这个包。

## 恢复开发的顺序

1. **先验证一个真实 PTY。** 在 `src/session.rs` 用 `portable-pty` 启动 shell，用 `vt100` 解析输出并限制回滚历史。先写一个进程内测试，验证输入、尺寸变化、退出码和子进程回收。会话由 daemon 持有，最后一个客户端断开时仍继续读取输出。
2. **再接入 Unix socket。** 在 `src/server.rs` 管理会话表、请求分发和订阅。创建仅当前用户可访问的运行目录，核对对端用户，处理重复启动和遗留 socket。限制消息和队列大小，避免一个慢客户端阻塞其他终端。
3. **实现重连。** 在 `src/client.rs` 实现控制请求和画面订阅。首次挂接或重连时获取完整快照，随后按会话 ID 和版本更新。断开订阅只释放连接，显式 `Close` 才请求结束会话。对未确认的输入不自动重发。若 daemon 重启后找不到原 ID，向 GUI 返回会话已丢失。
4. **独立验收后再接 GUI。** 在 `tests/` 中启动独立 daemon 进程，用临时目录隔离 socket。先验证下面的场景，再把 GUI 的 PTY 操作接到客户端接口。SSH 传输和跨 daemon 重启的环境重建留待后续。

## 首个端到端验收场景

- 客户端 A 创建 shell，记录会话 UUID 和 PID，在 shell 内设置一个临时变量并安排延迟输出。随后断开所有客户端。
- 等待输出产生后，客户端 B 重新连接。检查 UUID 和 PID 未变，首帧包含断开期间的输出，随后用变量计算表达式并检查独立的结果行，避免将命令回显误判为执行成功。
- 调整窗口尺寸，通过 `stty size` 核对 PTY 行列数。再执行 `exit 7`，确认最终画面和退出码可查询，子进程已回收，其他会话仍可输入。

补齐模块后可在仓库根目录单独验证 daemon。

```sh
cargo check --manifest-path daemon/Cargo.toml --locked
cargo test --manifest-path daemon/Cargo.toml --locked
cargo clippy --manifest-path daemon/Cargo.toml --all-targets --locked -- -D warnings
```
