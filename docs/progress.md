# Retty 实现与验证

当前实现沿用[产品设计](design.md)中的设备、工作页、终端三层模型。构建、导入、按键和部署条件见[使用指南](../README.md)。

## 主流程

| 场景 | 行为与代码 |
| --- | --- |
| 本机启动 | `src/app.rs` 恢复活跃工作页，首次直接进入本机终端。`src/storage.rs` 在后台合并写入，配置和运行状态各自经同目录临时文件原子替换。损坏的配置会触发临时工作区。 |
| 外观与行为 | `src/appearance.rs` 管理系统语言、主题和字体。`i18n/app/` 的中英文目录经 `build.rs` 编译。`src/ui/forms/settings.rs` 提供实时预览、取消还原、字体搜索、行为、快捷键和服务器管理。 |
| 批量导入 | `src/import.rs` 读取具体 SSH 别名和有限深度的 Include，也能解析粘贴的地址，按主机、用户与端口去重。导入不联网。 |
| 服务器托管 | `src/deploy.rs` 先经 SSH 转发读取 daemon 的真实状态，再按系统与架构选择载荷，完成哈希校验、上传安装、原子替换、安全升级和协议握手。根 `build.rs` 将已构建的 Linux x86_64、ARM64 载荷内嵌进桌面程序，单独复制主程序也能部署。`daemon/build.rs` 生成源码与锁文件指纹，同版本代码变化也能触发更新。`src/hosts.rs` 在工作线程中复用连接，处理取消、断线、挂回和重建。 |
| 快捷操作 | `src/ui/`、`src/app/input.rs`、`src/interact.rs` 和 `src/terminal.rs` 实现快捷键、输入法、选择、鼠标、查找和软换行链接。Rune 弹簧用于侧栏、表单、开关与按钮。终端字符和分隔线立即跟随尺寸变化。 |
| 分屏 | `src/split.rs` 以选择顺序和相对比例描述平铺、左右、上下布局。`src/app/groups.rs` 管理多组标签、键盘导航、拖动、放大和拆组。`src/app/restore.rs` 恢复分组并迁移旧的双栏状态。 |
| 导航与状态栏 | `src/ui/sidebar.rs` 分开活动设备和未连接设备。活动设备展开工作页，未连接设备只显示单行入口；点击入口会选择当前或首个工作页并开始连接。`src/ui/switcher.rs` 搜索工作页、主机、用户名和操作。`src/tray.rs` 复用已有运行状态提供原生菜单，macOS 默认开启，Linux 需桌面支持。 |
| 历史 | `src/history.rs` 在独立通道合并滚动请求。查找和跨屏复制使用历史查询。按帧修订号过滤迟到的实时画面。前台终端订阅间隔为 16 ms，后台为 1 s。 |
| 文件发送 | `daemon/src/cli.rs` 和 `daemon/src/transfer.rs` 在服务器校验输入、保存文件快照、计算摘要并通知订阅者。`send --json` 适合在 Agent 脚本中使用。 |
| 桌面收件 | `src/inbox.rs` 在后台载入收据和暂停标记，再处理每台设备的接收队列。确认消息丢失后，重试前会重新核对文件。`src/inbox/disk.rs` 管理断点、校验、持久化与导出。`src/inbox/changes.rs` 异步处理暂停、继续、标记已读与删除。`src/ui/inbox.rs` 支持筛选、搜索、拖出副本和单独连接收件。`src/inbox/preview.rs` 按需读取有限长度的纯文本或解码图片首帧。 |
| 文件操作 | `src/ui/inbox/actions.rs` 提供列表悬停入口和预览底栏。`src/inbox/launch.rs` 在后台检查已收副本，并使用 Rune 的系统定位、默认应用和应用选择对话框。自选应用通过独立参数交给系统启动器。 |
| 网络 | [网络模块](../net/README.md)按设备、目标主机和端口复用映射。托管与普通 SSH 都等待真实转发结果后再显示网络标记。点击可打开对应设备的管理面板，复制、打开、固定或关闭映射。 |

## 验证路径

- 默认检查运行 `cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 与 `cargo fmt --all --check`。客户端测试使用真实 PTY、Rune 无窗口运行时和临时 daemon。网络测试使用回环服务。中文分词回归测试直接调用 Rune 的词典分词接口，要求「中文分词测试」按词而非逐个汉字断开，防止 ICU4X 缺少 Chinese/Japanese 模型时静默退化。
- `scripts/test-ssh.sh` 启动隔离的密钥认证 SSH 服务，执行需主动启用的六项测试。包括普通 SSH 反向转发的端口冲突、重试、代理握手和关闭，以及托管连接的网络标记。覆盖带空格的安装目录、首次上传、相同文件免传、会话存活、分屏比例、目录与环境、初始化只执行一次、历史搜索、端口冲突、SSH 转发、取消标签、daemon 重启后恢复、独立 Agent 冷启动发送、离线收件和同名文件。另用 64 MiB 文件测试暂停、继续、传输期间的终端输入、断线与同一临时文件续传，并逐块对比内容。提供旧版 daemon 时，还验证活跃会话期间只替换磁盘程序，以及会话关闭后的下一次连接自动完成进程升级。
- `scripts/bundle.sh` 先构建静态 Linux x86_64 和 ARM64 服务端，再将它们内嵌进桌面程序并保留独立副本。设置 `RETTY_DAEMON_DIR="$PWD/target/release/daemons"` 后再运行 SSH 脚本可验证显式载荷路径；把主程序单独复制到空目录，并用 `RETTY_TEST_LOCAL_DAEMON` 指定独立的本机测试 daemon，可验证没有外部载荷时仍从内嵌字节自动部署。可通过 `RETTY_LINUX_SYSROOT` 为 Linux 桌面端指定兼容旧版 glibc 的链接目录。模拟器测试说明见 [daemon 文档](../daemon/README.md)。
- `scripts/test-desktop.py` 在 Linux x86_64 上通过 Xvfb 运行原生 X11 窗口，使用 XTest 操作输入、多行粘贴确认、分屏、设置、标签和收件箱，并比对接收文件与源文件。`RETTY_TEST_NATIVE_SSH=1 scripts/test-ssh.sh` 还会在真实窗口导入 SSH 别名、选择工作页，再启动独立的 SSH 会话发送文件，验证原生窗口中收件、查找、预览 CSV 和回到终端的全过程。设置 `RETTY_TEST_SCREENSHOTS` 后，测试还会将当前虚拟窗口的设置截图作为本机 PNG 预览用例。同时设置 `RETTY_TEST_SLOW_LINK=1` 会用原生指针在传输 16 MiB 文件期间暂停与继续。Rune 离屏预览使用临时状态，不连接用户的服务器。
- `scripts/test-system.py` 在独立 Xvfb 和 D-Bus 会话中验证托盘注册、终端计数、菜单动作和隐藏再开启。文件管理器、应用选择器和门户由测试服务模拟，`gio launch` 使用临时查看器验证完整的中文路径。不会操作个人桌面或启动用户的应用。
- 在真实 PTY 和无窗口 Rune 运行时测试数字键选择分屏、两轴拖动、多组修改、取消不启动进程、分屏恢复与输入焦点。收件测试覆盖文件被移走、替换为符号链接、取消选择应用、后台合并进度和完整接收后再展示操作。
- 可选 Vim 用例在独立临时目录中测试备用屏幕、调整窗口、中英文插入、保存和退出后的 Shell 画面。桌面收件测试会主动中断接收、篡改临时文件、移走成品、撤回排队文件，检查重连行为和保留范围。
- 发布版文本渲染测试可用 `cargo test --release --locked -p retty perf_render -- --ignored --nocapture` 复现。120×40 屏幕填充彩色中英文混合内容，连续采样 500 次。该测试只测生成文本与样式的 CPU 耗时，不涵盖布局、GPU 和传输。

| 当前 Linux 环境单次采样 | 优化前中位数 | 优化后中位数 | 优化后 P95 |
| --- | ---: | ---: | ---: |
| 普通画面 | 242 µs | 103 µs | 122 µs |
| 启用搜索高亮 | 790 µs | 256 µs | 266 µs |

### 发布包兼容性

本次 Linux x86_64 包使用 Ubuntu 20.04 的 glibc 2.31 开发文件链接桌面程序和本机 daemon。`readelf` 显示两者引用的最高 glibc 符号版本均为 2.30。用隔离的 glibc 2.31、X11 和 Mesa 用户态库复测原生窗口，沿用宿主内核与 Xvfb。包内的 x86_64 静态 daemon、QEMU 用户态模拟的 ARM64 静态 daemon 和 glibc 2.31 下的本机 daemon 各通过 11 项进程验收。测试使用系统的 `/bin/sh` 和 Vim。

### 文件传输期间的输入响应

在同一 Linux 主机上为测试 SSH 连接的两个方向各增加 30 ms 延迟，限制下行 2 MiB/s。使用相同的桌面测试程序、64 MiB 文件和 SSH 主连接，在下载期间依次请求 9 次 Shell 运算。计时从发出命令到桌面帧中出现对应输出行，包含轮询与画面同步。两轮测试均包含暂停、断线、重连和文件内容比对。

| 静态 Linux x86_64 服务端 | 中位数 | 最慢一次 |
| --- | ---: | ---: |
| 协议 4，连续发送 | 1074 ms | 1151 ms |
| 协议 5，接收端分配发送额度 | 114 ms | 147 ms |

运行 `RETTY_TEST_SLOW_LINK=1 RETTY_DAEMON_DIR="$PWD/target/release/daemons" scripts/test-ssh.sh` 可重测。脚本默认复制当前 daemon 并仅修改嵌入的构建指纹，模拟同协议旧构建，验证新程序安装后原进程号和会话不变，以及关闭会话后的下一次连接自动切换到新构建。另设 `RETTY_TEST_DAEMON_V4` 指向先前的协议 4 可执行文件时，可覆盖跨协议场景；`RETTY_TEST_DAEMON_PREVIOUS` 也可指定其他兼容旧构建。这是受控回环链路的一次采样，真实网络受丢包、抖动和拥塞影响。

## 参考与取舍

- [tty7 的安装流程](https://github.com/l0ng-ai/tty7/blob/main/crates/tty7-core/src/daemon/install/mod.rs)为按平台部署提供参考。Retty 随桌面包提供静态 Linux 服务端，用用户已有的 SSH 连接传输；先检查真实 daemon 状态，再比较摘要并协调升级。
- [kitty 的 SSH 实现说明](https://sw.kovidgoyal.net/kitty/kittens/ssh/)与 [WezTerm 的远程复用说明](https://wezterm.org/multiplexing.html)帮助区分交互登录与远程会话托管。Retty 保留 OpenSSH Host 别名，提供普通 SSH 入口，并让托管工作页、文件接收和转发共享同一主连接。
- [WezTerm 的分屏导航](https://wezterm.org/config/lua/keyassignment/ActivatePaneDirection.html)提供了按方向移动焦点的参考。Retty 组合已有标签，独立保留每组的焦点和尺寸。用户可以随时拆组，继续使用原进程。
- [Herdr Core](https://herdr.dev/core/) 的持续会话与命令行工作流提供了参考。当前保留重连原会话、文件交付、完成后提示和状态摘要，控制常用流程的维护成本。
- [Ghostty 的粘贴逻辑](https://github.com/ghostty-org/ghostty/blob/main/src/input/paste.zig)提供了检查换行和括号粘贴模式的参考。Retty 加入预览与目标标签校验，Esc 取消，确认前不会把按键发给 Shell。

## 边界

- 托管模式依赖 OpenSSH 非交互登录、Unix socket 转发和可执行的用户主目录。服务器策略可能在注销时回收后台进程。密码、首登确认和不支持的服务器可使用普通 SSH。
- 旧版本的本机或远端 daemon 若正在运行终端会保留原进程；磁盘程序仍可原子更新，后续空闲连接自动完成切换。协议 4 提供收件箱，协议 5 新增按接收速度分配发送额度；协议 1 的空闲服务也能通过非强制关闭完成升级。不兼容且繁忙的服务会报错。退出窗口保留托管进程，明确关闭在线标签会结束会话。
- 终端解析基于 vt100。图形扩展、复杂文字排版、嵌套 SSH 的目标推断、网络漫游和预测回显未作为当前能力承诺。原生 macOS 的 Finder 选中、应用选择、状态栏与窗口按钮仍需实机验证。已在 Linux 上对 Intel 与 Apple Silicon 的 macOS 目标执行 `cargo check --workspace --all-targets`。缺少 Apple SDK，ARM 检查跳过 BLAKE3 的 NEON 编译。尚未在物理 ARM64 主机、macOS 原生桌面、广域弱网及所有输入法中实测。

## 历史基线（macOS Apple Silicon，debug 构建）

| 测量项 | 指标与结果 |
| --- | --- |
| 离屏空载渲染（`1280×800 @2x`，121 帧 60 fps，`/bin/sh`） | GPU 初始化 `18.3 ms`；首帧 `35.94 ms`；帧 CPU `mean 0.334 ms`、`p50 0.220 ms`、`p95 0.277 ms`、`p99 7.090 ms`；超 16.67 ms 预算 `0/120` 帧；60 节点，109 字形 |
| 离屏高输出洪泛（`1280×800 @2x`，121 帧 60 fps，持续彩色输出） | GPU 初始化 `8.6 ms`；首帧 `56.63 ms`；帧 CPU `mean 41.620 ms`、`p50 41.589 ms`、`p95 42.075 ms`、`p99 42.928 ms`（每帧上限 128 KiB 解析，2049 字形，debug 未开优化） |
| 本地 daemon 生命周期（`retty --daemon`，`/bin/sh`，5 次均值） | 冷启动 + `hello`：`10.39 ms`；创建会话 `create`：`mean 1.99 ms`（`1.89–2.15 ms`）；首帧挂接 `attach`：`mean 14.18 ms`（`14.00–14.34 ms`）；快照 `snapshot`：`mean 14.03 ms`（`13.88–14.22 ms`） |
