# Retty 的 winit 补丁

源码来自 [Rune 的 winit 0.30.13](https://github.com/anomalyco/rune/tree/a179576570a87998f7495d69272826991650bffe/vendor/winit)，对应根目录 `Cargo.toml` 锁定的 Rune 提交 `a179576570a87998f7495d69272826991650bffe`。保留 `src/`、`build.rs`、`LICENSE`、`README.md` 和 `FEATURES.md`。从上游的 `Cargo.toml` 移除了未随库引入的示例与测试目标。

唯一调整的源文件是 `src/platform_impl/macos_ime.rs`。带正文的听写结果允许包含 CR、LF 和 CRLF。正常提交与点击时补交使用相同判断。单独的回车和其他控制字符仍由原按键路径处理。终端的多行粘贴确认由 Retty 负责。

升级 Rune 时，先检查其 macOS 输入实现是否已处理这两种提交路径。若仍需要补丁，从新版本同步上述文件并重新应用修改。若上游已修复，恢复根目录的上游依赖并移除这份副本，同时调整直接引用状态机的测试。

在仓库根目录运行以下命令。第一项直接编译 macOS 的输入状态机，在 Linux 上也能运行。实机听写步骤见 [macOS 测试说明](../../docs/macos-testing.md)。

```sh
cargo test --locked -p retty --test macos_ime
cargo test --locked -p retty --bin retty -- multiline --test-threads=1
```
