---
layout: home

hero:
  name: Retty
  text: 面向本地与云服务器的原生终端工作区
  tagline: 用 Rust 与 Rune 构建的低占用桌面终端——自动部署零配置静态 musl daemon、关窗不掉线、按需端口转发，也是人机协作的开放 Agent 工作区。
  image:
    src: /retty.svg
    alt: Retty
  actions:
    - theme: brand
      text: 安装与快速开始
      link: /getting-started
    - theme: alt
      text: 阅读设计理念
      link: /philosophy
    - theme: alt
      text: GitHub Releases
      link: https://github.com/cyber-fishing/retty/releases/latest

features:
  - title: 零配置远端托管，关窗不掉线
    details: 桌面端内嵌 Linux x86_64 / aarch64 静态 musl retty-daemon（协议 16）。首次 SSH 连接按 SHA-256 校验上传并原子安装，无需远端 Rust、root 或 systemd；重连原样恢复 Shell、进程、目录与滚回历史。
  - title: 机器 · 页面 · 分屏与毫秒级总览
    details: 临时终端随手即开，长期项目按「机器 → 页面 → 终端」组织。任意标签可随时组合为左右/上下/平铺分屏，拆组不中断进程；⌘K / Ctrl Shift K 一览全部页面实时快照。
  - title: 按需端口转发、网络共享与跨机 Mesh
    details: 点击远程终端中的 localhost 或 OSC 8 链接自动建立并回收本地映射；按机器一键开启反向混合代理共享本机网络（Linux 可选隔离 eBPF 透明桥接），并用 retty peers / exec / send --to 跨机互联。
  - title: 零厂商硬编码的 Agent 草稿本与收发箱
    details: 通过 retty hook 公共生命周期与标准 OSC 7501 / 9;4 接入任意 CLI Agent：在标签草稿本阅读 Markdown、LaTeX、Mermaid 与本地图片，实时同步 PREFS.md 偏好，用 retty send / inbox 双向断点续传文件。
---

<div class="retty-install-strip">
  <div class="retty-install-label">macOS 安装与升级（Homebrew Cask 推荐，或零依赖一键脚本 · SHA-256 校验，免 Gatekeeper 弹窗）</div>
  <pre><code>brew install --cask cyber-fishing/tap/retty
# 或不依赖 Homebrew 直接安装 / 原地更新：
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash</code></pre>
</div>

<div class="vp-doc" style="max-width: 1152px; margin: 0 auto; padding: 0 24px 64px;">

<RettyShot
  src="/images/pages.png"
  alt="Retty 页面总览与侧栏导航"
  caption="页面总览（⌘K / Ctrl Shift K）：跨机器与项目页面查看实时终端快照并一键跳转。"
/>

<div class="retty-shot-grid">
  <RettyShot
    src="/images/transfers.png"
    alt="Retty 双向文件收发箱"
    caption="双向收发箱（⌘⇧I / Ctrl Shift I）：离线排队、SHA-256 校验与断点续传。"
  />
  <RettyShot
    src="/images/toast.png"
    alt="Retty 状态图标与轻提示"
    caption="克制的桌面反馈：后台重连、状态信号与轻提示不抢焦点。"
  />
</div>

## 为什么做 Retty

多台云服务器与本地开发并存时，传统终端链路往往需要手工拼装四五套工具：靠 `tmux` 防止断线、靠反复敲 `ssh -L` 转发远程 Web 服务、靠 `scp` / `rsync` 来回拷图和日志、靠翻滚几百行纯文本勉强阅读 AI CLI 输出的表格和公式。

Retty 把最常发生的 80% 跨机器工作流收口进一套纯 Rust 原生终端与协议 16 单文件静态 daemon 里：

| 维度 | Retty 的选择 | 带来的直接结果 |
|---|---|---|
| **桌面渲染** | Rust + Rune 原生 GPU，零 Electron / WebView | 启动快、常驻内存约 50–60 MiB，高负载输入 p95 约 5–18 ms |
| **会话持久** | 内嵌双架构静态 musl `retty-daemon`（协议 16） | 远端无需预装工具、root 或 systemd；原地升级主控进程不中断运行中 Shell |
| **网络协作** | OpenSSH ControlMaster 通道分离 + `retty-net` | 点链接即自动建隧道并按空闲租期回收；按需反向共享本机网络且不污染系统代理 |
| **Agent 协作** | `retty hook` 通用 Trait + 标签草稿本 + 收发箱 | 零厂商硬编码，支持 Claude Code / Codex / Antigravity / OpenCode 等任意 CLI Agent |

## 从哪里开始阅读

- 了解核心支柱与「坚决不做清单」 → [设计理念与边界取舍](/philosophy)
- macOS / Linux / Windows 安装、自动更新与快捷键速查 → [安装、更新与快速开始](/getting-started)
- 深入机器导入、页面恢复、分屏与通知收纳中心 → [机器、页面、分屏与通知](/guide/workspace)
- 掌握零配置 daemon 自动部署、无感升级与只读观察 → [远端托管、协议 16 与无感升级](/guide/remote-daemon)
- 把你常用的 CLI Agent 接入草稿本与文件收发箱 → [Agent 草稿本、Hook 与收发箱](/agents/)

</div>
