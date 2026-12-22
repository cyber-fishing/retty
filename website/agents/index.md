# Agent 草稿本、Hook 与文件收发箱

Retty 为终端里的 CLI Agent 提供了一套**开放、低 Token、零厂商硬编码**的协作层：长篇回复与图表进草稿本，文件进双向收发箱，工作/阻塞状态进非抢焦桌面通知，回复风格由实时 `PREFS.md` 统一约束。

---

## 终端、双栏并排与全屏草稿本（Scratchpad）

任意运行中的终端标签都支持三种无缝切换的工作视图：

- **终端视图**：全屏专注交互式 Shell 与 TUI；
- **终端 + 草稿本双栏并排（`⌥ ⌘ E` / `Ctrl Alt E` 或标签栏「双栏」）**：左侧保留实时终端输出与审批提示，右侧并排浏览富文本回复或撰写草稿，中间分隔线支持自由拖动与双击复位；
- **全屏草稿本（`⇧ ⌘ E` / `Ctrl Shift E` 或标签栏「草稿本」）**：沉浸式阅读长报告、公式、图表与多步因果时间线。首次有 Agent 注册且当前终端空闲聚焦时默认自动打开（可在 **设置 → Agent** 关闭「Agent 接入时自动打开草稿本」）。

- **富文本因果时间线**：原生 GPU 渲染 GFM 表格、LaTeX 数学公式（`$...$` / `$$...$$`）、Mermaid 矢量流程图与本地图片（点击可缩放灯箱预览）；**同一轮对话内 AI 的连续多段输出自动合并到单条时间线步骤**。
- **防误发安全设计与空态直达引导**：
  - 未绑定 Agent 时，空时间线直接提供 **注入引导词** / **复制引导词** 按钮，无需跳转设置即可完成接入；同时主操作安全默认改为 **仅插入**（`⌘ Enter` / `Ctrl Enter` 先粘贴进终端核对），按 `⇧ ⌘ Enter` / `Ctrl Shift Enter` 才执行 **插入并回车**，杜绝误把草稿当 Shell 命令执行；
  - 已绑定 Agent 时，主操作直接 **发送给 Agent**（`⌘ Enter` / `Ctrl Enter`），加 `Shift` 为 **仅插入**；
  - 正文超过 `2048` UTF-8 字节或终端未开启括号粘贴时的多行草稿，会自动落盘为临时 Markdown 文件并向终端输入文件路径，防止大段文字误触发 Shell 执行；
  - 远端暂存与延迟回车全部受不可变 `TargetGuard` 保护——期间你切走标签、输入新字符或终端重置时，延迟回车自动静默取消，绝不串台误发。
- **跨终端对话恢复（协议 16）**：当 Agent 提供了稳定原生对话 ID（`agent_session_id`），你在同一主机用同一 Agent 恢复该对话时，原草稿、历史回复、置顶与附件引用自动带回（按 `sha256(host \0 conversation)` 分片归档；匿名终端永不落盘）。

---

## 零厂商硬编码接入：`retty hook` 公共生命周期

Retty **不会修改任何第三方 Agent 的私有配置，也不在 Daemon 中硬编码任何厂商逻辑**。任意支持终端命令的 Agent 只需在 Retty 终端内阅读内置引导即可一次性完成自举：

```bash
# 查看精简运行时 Skill（供 Agent 日常加载）
retty skill

# 查看一次性自举配置与验证手册
retty skill --setup

# 端到端自检当前会话绑定、偏好与投递链路
retty verify --json
```

### 四阶段公共 Hook 运行时

支持生命周期钩子的 Agent 可直接将宿主事件接到 `retty hook <start|turn|stop|end>`，无需自己维护本地 `.owner` 或 `binding-*.json` 缓存文件：

| 阶段 | 命令 | Daemon 统一保障的不变量 |
| --- | --- | --- |
| **会话开始** | `retty hook start --id <slug> --name <Name>` | 空 PTY `if_unbound` 保护、设置 `run_state=idle`、Retty 外 `<1 ms` 无感空转 |
| **轮次开始** | `retty hook turn --id <slug> --name <Name> --prefs-format <fmt>` | 断连/重启后自动自愈 `binding_id`、轮内 `invocationNum > 0` 防抖、设置 `working` 并实时注入 `$RETTY_PREFS` |
| **等待确认（可选）** | `retty hook turn --prefs-format none --state blocked` | `<50 ms` 返回 `{}`，立即向桌面端推送 `Blocked` 悬浮提示 |
| **轮次结束** | `retty hook stop --id <slug> --name <Name>` | 自动过滤子代理（`is_subagent` / `parent_conversation_id` / `root_conversation_id`）、校验权威 `binding_id`、零额外 Token 采集最终 Markdown + 打包本地图片并去重 |
| **会话结束** | `retty hook end --id <slug> --name <Name>` | 精准释放 `(session_id, id, conversation_id)` 租约，不影响新会话 |

`--prefs-format` 原生适配多种宿主输出契约：`auto`、`inject-steps`、`additional-context`、`plain` 与 `none`。对于不支持钩子的 Agent，可直接按精简 `SKILL.md` 降级使用 `retty register --ensure` 与 `retty note`。

- **重启恢复与关机冻结声明（可选）**：协议 17 支持在 `retty hook` JSON 负载中附带 `resume_cmd` / `resumeCommand`（单行 ≤512 字节且拒绝控制字符）及可选 `"env": {...}` 补充变量（或通过 `retty register --resume-cmd "<cmd>"` 注册）；`retty hook` / `retty register` 同时会自动从 Agent 进程捕获脱敏后的 `cwd` 与 `PATH`/工具链环境增量（凭据类变量绝不落盘）。关机前执行 `retty freeze` 或在桌面端点击「冻结工作区」，重启后一键「解冻工作区」即可原位注入环境、拉起 Agent 并接回原对话草稿本。

---

## 实时回复偏好（`PREFS.md`）与专属 Agent 设置

在 **设置 → Agent** 中可一站管理自动打开草稿本开关、Agent Skill 引导、全局回复偏好与已注册 Agent 列表。编辑你的全局回复偏好（语言风格、结论先行、结构模板、输出前自检清单）后，Retty 会通过唯一写者 `PrefsStore` 同步到各台主机的 `$RETTY_PREFS`：

- 接入 `retty hook turn` 的 Agent 每轮自动获得最新偏好，修改立即生效，无需重启 Agent；
- 手动模式或脚本也可随时通过 `retty prefs` 读取最新偏好正文。

---

## 双向文件收发箱（`retty send` / `retty inbox`）

<RettyShot
  src="/images/transfers.png"
  alt="Retty 双向文件收发箱"
  caption="在桌面端按 ⌘⇧I / Ctrl Shift I 打开收发箱，查看远端发回的报告/图表，或主动向远端主机发送文件。"
/>

```bash
# 远端 Agent 或脚本向桌面发件（离线自动排队，重连后按 SHA-256 校验断点续传）
retty send ./report.pdf
retty send --json -- "实验结果 01.csv" ./chart.png

# 查看待投递队列 / 撤回未完成发件
retty outbox --json
retty cancel <TRANSFER_ID>

# 查看桌面主动发到本机的文件（存放于 ~/.retty/inbox/）
retty inbox --json
```

- **桌面主动发件与 GUI 路径拉取**：在 **工具 → 收发箱** 选择目标机器与本地文件发送（优先 `rsync`，依次回退 `scp` 与 SSH 直传，单文件上限 `4 GiB`，绝不自动打开或执行收到的文件）；点击顶部 **拉取路径** 也可直接输入远端或本机文件路径，无需敲 `retty send` 命令即可将文件拉入收发箱。
- **数据流控**：下载大文件走独立数据通道并按链路 RTT 与吞吐动态授予发送额度，防止文件传输挤占交互式终端输入延迟。

---

## 外部程序状态信号（OSC 7501）

即使不接入 `retty hook`，任何脚本、构建工具或 CLI 都可以用标准 [OSC 7501](https://control-codes.page/osc/program-status/) 向标签栏与桌面通知上报状态：

```bash
# 标记当前标签阻塞等待人工确认
printf '\033]7501;state=blocked:kind=question\007'

# 清除状态标记
printf '\033]7501;state=clear\007'
```
