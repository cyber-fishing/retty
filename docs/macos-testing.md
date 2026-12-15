# macOS 原生窗口回归

`scripts/test-macos.sh` 面向 **`scripts/build-macos.sh` / `scripts/bundle.sh` 产生的真实 `Retty.app`**。它在已登录的 macOS 图形会话中启动 bundle 内的可执行文件，检查签名、运行进程路径、客户端版本和后台构建指纹，再使用 AppKit accessibility 坐标与 CoreGraphics HID 事件测试真实窗口。

这不是 Xvfb、无窗口 Runtime 或单元测试的替代品。Linux 上只能运行夹具自检，不能把结果记为 macOS 原生通过。

## 安全边界

- 每个场景使用独立的临时 `HOME`、`RETTY_CONFIG_DIR`、`XDG_RUNTIME_DIR`、socket 和可控 Python PTY shell；不继承账号 token、SSH 设置、`RETTY_SOCKET` 或调用者的 `DYLD_*`。
- 只向本次启动的 PID 发送原生事件。驱动通过 AX 元素 `pane-primary`、`pane-secondary` 等读取实际逻辑坐标，不点击其他窗口。
- URL 全部是 `127.0.0.1` 上随机端口的静态测试页。页面无外部资源，不执行登录或真实网页操作。
- 一个仅注入被测 App 的小型观察库记录真实 `NSWorkspace openURL:` 调用。默认 `observe` 模式记录后阻止浏览器启动；只有 `--allow-browser` 才调用原始 AppKit 实现并等待本机 HTTP 接收。
- 同一观察库把被测进程的 `generalPasteboard` 映射到唯一命名剪贴板。驱动只写这个命名剪贴板，**不读取、不清空、不恢复用户通用剪贴板**。
- 正常结束和异常结束都会尝试终止 App、强制关闭私有后台与 PTY、删除 socket、释放命名剪贴板和临时目录。报告只写计数、版本、缩放及脱敏错误，不写完整 URL、主目录、临时路径或输入内容。
- 工具不请求系统权限、不改默认浏览器、不换输入法、不改系统设置。

为保留隔离，自动入口直接执行 bundle 的 `Contents/MacOS/retty`，而不是 `/usr/bin/open`。这覆盖相同 AppKit 可执行文件和窗口路径，但不声称覆盖 LaunchServices/Finder 的进程激活语义；Finder 启动仍列在人工补充项中。

## 准备

先按正常打包流程构建：

```sh
CARGO_TARGET_DIR=./target CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=2 \
  ./scripts/build-macos.sh
```

确认在活动的 WindowServer 会话中运行，不要通过无图形界面的 SSH/tmux 服务上下文执行。首次运行会在 `target/macos-native/tools/` 编译 `native-driver` 和 `url-observer.dylib`，不需要第三方包或网络。

驱动不会弹出授权框。若返回权限跳过：

1. 在 macOS「系统设置 → 隐私与安全性 → 辅助功能」中授权该固定路径下的 `native-driver`。
2. 若系统单独要求，也在「输入监听」中授权它。
3. 重新运行同一命令。不要把权限授予 Retty 来代替驱动授权。

## 自动复测入口

在现有屏幕上自动识别缩放：

```sh
./scripts/test-macos.sh --scale auto
```

默认会执行链接、键盘、粘贴、分屏和清理，但会明确把“浏览器实际打开／HTTP 接收”记为 **skipped**，因此整份报告不会被误记为完整通过。观察模式仍能严格验证每次点击只到达一次 `NSWorkspace`，且完整 URL 没有丢失 query、转义或 fragment。

允许默认浏览器打开本地测试页，并完成实际接收验证：

```sh
./scripts/test-macos.sh --scale auto --allow-browser
```

这会为每次普通点击和 ⌘ 点击打开一个本地测试页；测试器不会修改默认浏览器。若不希望浏览器出现测试标签页，使用默认观察模式。

分别在 1× 与 2× 屏幕复测。窗口会被移动到对应屏幕，并重新读取 backing scale；找不到目标屏幕时结果为 skipped 而不是 passed：

```sh
./scripts/test-macos.sh --scale 1 --allow-browser
./scripts/test-macos.sh --scale 2 --allow-browser
# 或在同时具有两类屏幕时：
./scripts/test-macos.sh --scale all --allow-browser
```

单独复测一个原生用例：

```sh
./scripts/test-macos.sh --scale 2 --case links
./scripts/test-macos.sh --scale 2 --case keyboard
./scripts/test-macos.sh --scale 2 --case paste
./scripts/test-macos.sh --scale 2 --case split
```

`--case` 可重复。子集运行只代表子集结果，不应据此勾掉整份验收清单。

### 新后台与旧后台升级

新会话使用 bundle 自己启动的后台，并核对运行中的 build ID：

```sh
./scripts/test-macos.sh --scenario new --scale auto --allow-browser
```

旧后台场景必须由调用者提供一个不同构建的旧 `retty-daemon`。脚本先让它在私有 socket 中运行一个可控 PTY，再启动新 App；不接触已有后台。升级后要求 hello 返回新 bundle 的指纹，并继续对保留下来的夹具会话执行原生输入：

```sh
./scripts/test-macos.sh --scenario old \
  --old-daemon /path/to/previous/retty-daemon \
  --scale auto --allow-browser
```

同时跑两种场景可使用 `--scenario all`。未提供旧二进制、旧新指纹相同、权限不足或缩放不可用都会分别报告，不能用新后台结果代替旧后台升级结果。

### 自动覆盖

- 四段带**硬换行**的 OSC 8：每段都有独立、完整且不同的 loopback 目标；另有一个纯文字 URL。
- 每个目标的普通点击与 ⌘ 点击：完整 URL 的系统调用必须恰好一次；`--allow-browser` 时本机 HTTP 请求也必须恰好一次。HTTP 不会携带 fragment，因此系统调用负责验证 fragment，接收器验证 path/query。
- 拖选、拖出取消、Shift 拖选、Shift 点击和多行纯色背景上的点击：均不得产生 URL 调用。
- `test-terminal.py` 的全部十组键协议语料，包括 Kitty、modifyOtherKeys、Shift+Enter、Shift+Up 与控制键，逐组比较 PTY 实际字节。
- 私有命名剪贴板上的多行粘贴：确认前零字节，⌘+Enter 后精确送达，Escape 取消后零字节。
- 通过原生 ⌘D、AX 定位“添加”、Enter 创建分屏；随后在两个 pane 分别点击与按键，验证焦点和输入路由。
- 每个场景单独验证私有进程与 socket 回收。报告中的 `manual` 始终与 `automated` 分开。

结果写入 `target/macos-native/native-results.json`。退出码：`0` 为所选自动项全部通过，`3` 为失败，`4` 为存在跳过或未运行原生覆盖。终端输出和 JSON 均不包含真实链接、主目录或输入内容。

## 人工补充验证

中文候选需要真实输入法及候选窗口。CoreGraphics 的 Unicode 文本注入不等于 IME，因此本套件不伪造这项通过。人工结果应单独记录，至少包含 macOS 版本、架构、bundle 客户端版本、后台 build ID、屏幕缩放和日期；不要记录输入文本、完整链接或主目录。

| 人工项 | 通过标准 | 结果（Pass / Fail / N/A 与原因） |
| --- | --- | --- |
| Finder/LaunchServices 启动 | 从打包产物启动，核对 Dock 图标与运行版本；不连接真实服务器 | 未测 |
| 中文输入法候选 | 中文候选框跟随真实光标；上屏一次且只提交一次；切换分屏后候选不串到另一 PTY | 未测 |
| 预编辑原地换行 | 把光标移到末行最后一格。输入中文、组合音标和 Emoji，确认整字折行，候选窗口跟随插入点，底部临时腾出空间。缩放、缩窄分屏和删除文字后布局跟随，取消后原画面恢复，没有弹出的输入框 | 未测 |
| 长语音听写 | 分别听写长单行和含换行的多段文字。停止后蓝色预编辑消失，终端收到完整定稿一次。再试在听写中点击终端，确认文字没有丢失或重复。关闭括号粘贴后，多行文本应按设置先显示确认框 | 未测 |
| 1× 绘制与命中 | 四段 OSC 8、文字 URL、背景行与点击位置一致；无偏移一行／一列 | 未测 |
| 2× 绘制与命中 | Retina 下结果相同，无不必要的像素坐标换算 | 未测 |
| 多行纯色背景 | 三行背景连续、无色缝；拖动和点击不触发链接 | 未测 |
| 中文输入与粘贴组合 | 候选上屏、取消粘贴、确认粘贴和 Shift+Enter 互不吞事件 | 未测 |
| 正常用户会话 | 通用剪贴板未变；默认 observe 模式没有浏览器标签；退出后无私有监听器 | 未测 |

若人工项是 release 验收的必需项，必须在该独立人工记录中明确通过；自动 JSON 的 `manual.status = not_run` 不是通过。

## Linux／静态自检

```sh
./scripts/test-macos.sh --self-test
python3 -m py_compile scripts/test-macos.py scripts/test-macos-fixture.py
```

自检核对与现有终端语料逐字节一致、OSC 8／背景夹具、loopback URL 限制、观察日志解码和报告脱敏。它不会启动 Retty、访问浏览器或声称验证 AppKit。当前环境若不是 macOS，Objective-C 驱动、TCC 权限、Retina、系统 URL 打开及 IME 仍需由协调者在 Mac 上验证。
