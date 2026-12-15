# 终端兼容性与 CLI 验收

用程序实际需要的交互确定优先级。终端按当前 PTY 收到的控制序列选择行为，不检查进程名。列在官方指南里的终端是对照样本。CLI 版本、键位配置和中间的 SSH 或 tmux 都可能影响实际结果。

| 程序及依据 | 用 Retty 验证的场景 | 本轮验证范围 |
| --- | --- | --- |
| [Claude Code 终端设置](https://code.claude.com/docs/en/terminal-config) | 以 Ghostty、Kitty、iTerm2、WezTerm 等为参照，检查 Shift+Enter 换行、Enter 提交、自动主题和焦点。其他支持 Kitty 键盘协议的终端还要核对 CLI 版本 | 2.1.346 启动和探测 |
| Codex CLI [键盘实现](https://github.com/openai/codex/blob/main/codex-rs/tui/src/tui/keyboard_modes.rs)及[启动探测](https://github.com/openai/codex/blob/main/codex-rs/tui/src/terminal_probe.rs) | 检查键盘增强进出、光标查询、备用屏滚轮、多行粘贴及同步刷新 | 0.177.4 启动和探测 |
| [Antigravity CLI 输入说明](https://antigravity.google/docs/cli/prompting/) | Shift+Enter 和 Ctrl+J 换行。登录地址各行及带 OSC 8 的认证按钮均应打开原始网址 | 启动、探测及替换为测试网址的登录界面回放 |
| [Gemini CLI 快捷键](https://geminicli.com/docs/reference/keyboard-shortcuts/) | 核对默认换行键与提交键，检查中文输入法确认候选后是否误提交 | 仅核对文档 |
| [Copilot CLI 命令参考](https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference) | 根据终端设置核对 Shift+Enter、Alt+Enter 及粘贴 | 仅核对文档 |
| [OpenCode 终端建议](https://opencode.ai/docs/cli/)及[按键配置](https://opencode.ai/docs/cli/keybinds) | 按配置检查 Shift、Ctrl、Alt 与 Enter 的组合以及 Ctrl+J。改变分屏大小后检查重绘 | 仅核对文档 |

## 探测和处理

在隔离的空 HOME 中断网启动前三个 CLI，都观察到 CSI ? u 和 OSC 11 查询。Codex 请求键盘标志 7，Antigravity 请求 5 并启用 modifyOtherKeys 2。这些值来自本机实测，版本更新后可能变化。上述程序已通过 Retty 的 PTY 进入欢迎或登录页，未登录，也未向模型发送消息。

- [Kitty 键盘协议](https://sw.kovidgoyal.net/kitty/keyboard-protocol/)支持按键消歧（标志 1）、报告所有可识别的按键（8）和附带输入文本（16）。不报告按键释放、重复类型（2）和备用键码（4）。程序请求 5 或 7 时，查询返回实际启用的 1。主屏与备用屏分别保留最多 32 层模式。在消歧模式中 Shift+Enter、Alt+Enter、Ctrl+Enter 分别发送 CSI 13;2u、13;3u、13;5u，Enter 仍为 CR。退出后恢复原有输入。没有协商时，程序若支持 Ctrl+J，可用它换行。
- 查询由持有 PTY 的解析器按收到时的屏幕状态回答。每批回复限制在 8 KiB 内，待写批次上限为 16。多个窗口看同一帧时不会各自回包。颜色使用创建会话或最近更新的主题，未收到设置时使用默认深色。
- [同步刷新](https://github.com/contour-terminal/vt-extensions/blob/master/synchronized-output.md)只冻结可见画面。程序遗漏结束序列时，250 ms 后恢复显示。焦点事件仅在程序启用 1004 模式且状态切换时发送。
- 听写和输入法预编辑在终端光标处以带下划线的文字显示。长文本按格子折行，正文里的换行另起一行。到达末行时临时上移显示区域，取消后恢复。预编辑不写入终端历史。多行定稿沿用括号粘贴和多行确认设置，视觉折行不会额外发送回车。
- 主屏程序未使用同步刷新时，如果一段输出以上移光标或隐藏光标开头，Retty 会为跨次读取的重绘最多保留上一帧 16 ms。光标回位或输入位置已出现编辑结果时立即解除等待。普通文本回显和备用屏不触发这项等待。程序通过 OSC 7501 报告工作中时，主屏默认光标随文字固定绘制，仍尊重程序指定的光标样式和显隐。
- 普通屏幕调整列数时按软换行重排，历史上限仍为 4000 行。复制会连接软换行，保留程序输出的硬换行。备用屏大小变化后由 TUI 重绘。
- 支持 HTTP(S) 的 OSC 8 地址，单个网址最长 8192 字节。解析器对单条 OSC 设置 2 MiB 上限，超长或中断的控制序列整体丢弃。程序只输出多段普通文本且主动换行时，不能可靠推断完整网址。此时不会跨独立行拼接。链接数据已被旧服务丢弃时，需要升级后让程序重新输出。
- XTGETTCAP 支持 TN、Co 和 RGB，DECRQSS 可查询当前文字样式与上下边界。支持批量颜色查询和 [2031 亮暗变化通知](https://contour-terminal.org/vt-extensions/color-palette-update-notifications/)。程序需先启用 2031，重复设置同一亮暗模式不会发通知。
- DEC 2027 默认关闭。启用后按字素簇处理组合重音、旗帜、变体选择符和 ZWJ 表情。单元格最多保存 22 字节，超长组合仍有限制。支持隐藏文字、删除线、多种下划线和块状、竖线、下划线光标。
- 程序启用 1003 时只在指针切换单元格时报告移动。Shift 保留选择操作。已接入 OSC 133 的 shell 可上报提示符、命令和输出的边界及退出码，最多保留 128 条。重连时忽略首帧携带的历史剪贴板写入。

### OSC 133 命令块

在终端中右键打开命令块菜单。macOS 使用 **⌘↑ / ⌘↓** 定位上一个/下一个命令块，**⇧⌥⌘C / ⇧⌥⌘O** 复制当前命中块的命令/输出；其他平台使用 **Ctrl+Alt+↑ / Ctrl+Alt+↓** 和 **Ctrl+Shift+Alt+C / Ctrl+Shift+Alt+O**。未手动定位时，复制目标是最近一条已开始执行的命令，而不是尚未提交的新提示符。

该功能依赖 shell 主动发送 OSC 133；A/B/C/D；直连、托管与 SSH 使用同一边界数据，不按提示符文本猜测。首次定位默认选最近一条已开始执行的命令，之后按上下方向移动并短暂标记命中区域，不发送输入、不移动 shell 光标，也不自动执行或上传复制内容。命令取 B–C，输出取 C–D；运行中但尚未收到 D 的命令只能复制命令，不能复制未完成输出。缺少 B/C/D、边界顺序异常、已淘汰或不在保留历史中的范围会禁用相应动作；空输出仍可复制为空字符串。软折行会拼合，硬换行保留，终端样式与 OSC 序列不进入剪贴板。切换备用屏时不提供命令块动作；列宽变化会丢弃重排前的旧边界，等待 shell 后续上报新标记。重挂后以 daemon 帧中的绝对行号重新校验选中块，异步历史读取期间若生命周期或边界变化则放弃复制。

- 图片支持 [Kitty 直接传输](https://sw.kovidgoyal.net/kitty/graphics-protocol/)（RGB、RGBA、PNG）、[iTerm2 单条内联图片](https://iterm2.com/documentation-images.html)（PNG、JPEG）和常用 SIXEL 位图。单条控制序列上限 2 MiB，可见及历史图片合计最多 32 个位置、4 MiB RGBA。原生像素、`px`、显式单元格和单边自动尺寸按真实单元格计算；历史、备用屏和恢复快照共享一致的锚点与生命周期。逐视口裁剪支持部分滚动和分屏边缘。未实现动画、文件或共享内存取图、百分比尺寸及区域滚动后的图片重排。逐项能力、删除选择器和资源上限见[内联图片兼容性](graphics-compatibility.md)。

## 复测

Linux 窗口测试依赖 Xvfb、xwininfo 和 XTest，图片测试另需 Pillow。各脚本使用私有显示器或隔离的临时目录。真实 CLI 启动检查需要 bwrap 和对应的本地程序，注意区分跳过与通过。

```sh
cargo test --workspace --locked -- --test-threads=1
scripts/bundle.sh
python3 scripts/test-terminal.py
python3 scripts/test-keys.py
python3 scripts/test-terminal-graphics.py
python3 scripts/test-grid-background.py
python3 scripts/test-terminal-tui.py
# 用旧版后台程序验证跨版本重挂与链接点击
RETTY_TEST_DAEMON_PREVIOUS=/path/to/old/retty-daemon python3 scripts/test-link-upgrade.py
python3 scripts/test-agent-startup.py
scripts/test-ssh.sh
```

验收时在直连和托管窗口各发 17 项通用查询，另以 OSC 7501 作对照。用实际按键核对终端写入 PTY 的字节，用截图像素检查三种图片的 1×/2× 显示、窗口调整、部分滚动、删除与清屏；托管图片测试还重启前端核对重挂。SSH 测试使用隔离的 OpenSSH 服务，逐字节核对键盘标志、浅色背景、换行、回车和括号粘贴；图片快照往返需在同一隔离环境另行验证。

跟踪 [键盘 #4](https://github.com/cyber-fishing/retty/issues/4)、[重排与复制 #5](https://github.com/cyber-fishing/retty/issues/5)、[查询与显示 #6](https://github.com/cyber-fishing/retty/issues/6) 和 [CLI 验收 #7](https://github.com/cyber-fishing/retty/issues/7)。登录后的实际编辑操作仍需在相应 CLI 中验证。
