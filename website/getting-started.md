# 安装、更新与快速开始

Retty 为 **macOS（Apple Silicon / Intel）**、**Linux（`x86_64` / `arm64`）** 与 **Windows（`x86_64`）** 提供原生安装包与便携包，每个产物均附带 `.sha256` 校验文件与汇总 `SHA256SUMS.txt`。

| 平台 | 架构 | 安装包 | 便携包 | 支持范围 |
| --- | --- | --- | --- | --- |
| **macOS** | `arm64` / `x86_64` | `Retty-<ver>-<arch>.dmg` | `retty-macos-<arch>.tar.gz` | 完整功能（本机与远端托管、草稿本、收发箱、转发/共享、Mesh） |
| **Linux** | `x86_64` / `arm64` | `retty_<ver>_<amd64\|arm64>.deb` | `retty-linux-<arch>.tar.gz` | 完整功能 + 可选 `retty-net-helper` Linux cgroup v2 eBPF 透明桥接 |
| **Windows** | `x86_64` | `Retty-<ver>-windows-x86_64.msi` | `Retty-<ver>-windows-x86_64.zip` | 原生 ConPTY（PowerShell / `cmd.exe`）+ 系统 OpenSSH；托管 daemon、收发箱与反向共享仅限 Unix 桌面端 |

---

## macOS（Homebrew 推荐 / 一键脚本）

macOS 发布包当前采用本机临时签名（未经过 Apple Developer 公证）。浏览器直接下载的 `.dmg` 会附带 `com.apple.quarantine` 扩展属性导致 Gatekeeper 拦截。

### 方式一：Homebrew Cask（推荐）

通过官方 Tap [cyber-fishing/homebrew-tap](https://github.com/cyber-fishing/homebrew-tap) 安装，自动校验双架构 SHA-256、安装 `/Applications/Retty.app`、将 `retty` CLI 链接到 `PATH` 并清除校验后的 quarantine 标记：

```bash
brew install --cask cyber-fishing/tap/retty

# 后续升级
brew upgrade --cask retty

# 卸载（不删除配置、草稿本与后台 daemon）
brew uninstall --cask retty
```

### 方式二：零依赖终端一键脚本（安装与原地更新）

如果没有安装 Homebrew，可直接运行官方公开脚本（安装与后续升级共用同一条命令）：

```bash
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash
```

脚本源码公开于 [scripts/install-macos.sh](https://github.com/cyber-fishing/retty/blob/main/scripts/install-macos.sh)，执行过程严格校验：

1. 自动识别 `arm64` / `x86_64`，仅通过 HTTPS 请求官方 `cyber-fishing/retty` 最新稳定版（跳过 draft / prerelease）；
2. 比对已安装的 `Retty.app` 版本，已是最新时直接退出；
3. 下载 `.dmg` 与 `.sha256`，同时核验本地 SHA-256 摘要与 GitHub API digest；
4. 检查桌面窗口是否仍在运行（**后台 `retty --daemon` 及其托管的持久 Shell 无需关闭**），校验 `codesign --verify --deep --strict` 后原子替换 `Retty.app`（失败自动回滚）；
5. 自动将 `Retty.app/Contents/MacOS/retty` 软链到 `/usr/local/bin/retty`（不可写时回退 `~/.local/bin/retty`）。

### 常用脚本参数

```bash
# 预演：只输出将要下载的版本、URL 和目标路径，不写磁盘
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash -s -- --dry-run

# 安装指定版本
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash -s -- --version v1.5.0

# 卸载 Retty.app 与 CLI 软链（不删除配置、草稿本、收发箱或后台 daemon）
curl -fsSL https://cyber-fishing.github.io/retty/install-macos.sh | bash -s -- --uninstall
```

### 手动下载 DMG

前往 [GitHub Releases](https://github.com/cyber-fishing/retty/releases/latest) 下载对应架构的 `.dmg` 与 `.sha256`，校验通过并拖入「应用程序」后，若首次打开提示无法验证开发者，执行：

```bash
shasum -a 256 -c Retty-*-arm64.dmg.sha256
xattr -dr com.apple.quarantine /Applications/Retty.app
```

---

## Linux（DEB 与便携包）

前往 [GitHub Releases](https://github.com/cyber-fishing/retty/releases/latest) 下载对应架构包（`.deb` 同时包含 `/usr/bin/retty`、`/usr/bin/retty-daemon`、`/usr/bin/retty-net-helper` 与桌面入口）：

- **Debian / Ubuntu（`.deb`）**：
  ```bash
  sha256sum -c retty_1.5.0_amd64.deb.sha256
  sudo apt install ./retty_1.5.0_amd64.deb
  ```
- **通用发行版（`.tar.gz`）**：
  ```bash
  sha256sum -c retty-linux-x86_64.tar.gz.sha256
  tar -xzf retty-linux-x86_64.tar.gz
  ```

---

## Windows（MSI 与便携 ZIP）

前往 [GitHub Releases](https://github.com/cyber-fishing/retty/releases/latest) 下载：

- **当前用户 MSI 安装包（推荐）**：`Retty-<version>-windows-x86_64.msi`，支持覆盖升级与系统「已安装的应用」干净卸载。
- **便携 ZIP 包**：`Retty-<version>-windows-x86_64.zip`，解压后直接运行 `retty.exe`。

PowerShell 校验 SHA-256：

```powershell
Get-FileHash .\Retty-1.5.0-windows-x86_64.msi -Algorithm SHA256
```

::: info 自动更新
Retty 默认在后台检查 GitHub Releases（可在 **设置 → 行为** 中关闭或手动检查），下载更新前强制核验 SHA-256 摘要、版本号与签名。也支持命令行直接检查和更新：
```bash
retty --check-update
retty --update
```
:::

---

## 从源码构建

前置依赖：较新的稳定版 Rust（全工作区锁定 `Cargo.lock`，统一使用 `--locked`）；macOS 需 Xcode Command Line Tools；Linux 打 DEB 包需 `dpkg-dev` 与 `desktop-file-utils`；Windows 打 MSI 包需 Rust MSVC、Windows SDK 与 WiX 3。

```bash
git clone https://github.com/cyber-fishing/retty.git
cd retty

# 构建发布包并立即启动（macOS / Linux）
./run.sh

# 仅构建各平台安装包与 SHA-256 校验文件
./scripts/build-macos.sh --dmg   # macOS .app + DMG + tar.gz
./scripts/build-linux.sh         # Linux DEB + tar.gz（内嵌双架构 musl daemon）
./scripts/build-windows.ps1      # Windows PowerShell 7: MSI + ZIP
```

---

## 首次使用：3 分钟跑通工作流

1. **打开本机终端**：启动后默认进入本机终端，无需任何配置即可开始工作。
2. **接入第一台服务器**：按 `⌘ ,` / `Ctrl ,` 打开 **设置 → 服务器**，输入地址点击 **保存并连接**，或直接扫描导入 `~/.ssh/config`（支持 `Include`，提供 **导入并连接**）；已保存但离线的主机可在侧栏底部「已保存离线」折叠区或点击 **+** 一键连接，Retty 会自动校验并部署远端 `retty-daemon`。
3. **组织页面与分屏**：右键机器创建项目页面（指定常用根目录与环境变量），按 `⌘ T` / `Ctrl Shift T` 新建标签，按 `⌘ \` / `Ctrl Shift \` 直接向右分屏（`⇧ ⌘ \` / `Ctrl Alt \` 向下分屏），或按 `⌘ D` / `Ctrl Shift D` 编排多窗格布局。
4. **接入 CLI Agent**：在草稿本空态或 **设置 → Agent** 中点击 **注入引导词**（或运行 `retty skill --setup`）完成一次自举接入，随后按 `⌥ ⌘ E` / `Ctrl Alt E` 开启终端+草稿本双栏并排，或按 `⇧ ⌘ E` / `Ctrl Shift E` 切入全屏草稿本。

---

## 常用快捷键速查

所有快捷键均可在 **设置 → 快捷键** 中自定义与检测冲突（核心终端控制键如裸 `Ctrl+C`、`Ctrl+D`、`Ctrl+Z` 受保护以防误劫持 Shell 信号）。

| 操作 | macOS | Linux / Windows |
| --- | --- | --- |
| 打开设置 | `⌘ ,` | `Ctrl ,` |
| 页面总览 / 命令面板 | `⌘ K` | `Ctrl Shift K` |
| 清空终端输出 | `⇧ ⌘ K` | `Ctrl Alt K` |
| 新建页面 | `⌘ N` | `Ctrl Shift N` |
| 新建 / 关闭终端 | `⌘ T` / `⌘ W` | `Ctrl Shift T` / `W` |
| 切换标签 | `⌘ [` / `]` | `Ctrl Shift [` / `]` |
| 向右 / 向下直接分屏 | `⌘ \` / `⇧ ⌘ \` | `Ctrl Shift \` / `Ctrl Alt \` |
| 组合或调整分屏 | `⌘ D` | `Ctrl Shift D` |
| 切换窗格 / 调整分隔线 | `⌘ Shift 方向键` / `⌘ Shift ⌥ 方向键` | `Ctrl Shift 方向键` / `Ctrl Shift Alt 方向键` |
| 切换侧栏 / 工具抽屉 | `⌘ B` / `⇧ ⌘ B` | `Ctrl Shift B` / `Ctrl Alt B` |
| 打开通知中心 / 跳往下一个待处理会话 | `⇧ ⌘ M` / `⇧ ⌘ U` | `Ctrl Shift M` / `Ctrl Shift U` |
| 粘贴文本、截图或文件 | `⌘ V` | `Ctrl Shift V` |
| 查找历史 / 上下匹配项 | `⌘ F` · `⌘ G` / `⇧ ⌘ G` | `Ctrl Shift F` · `Ctrl Shift G` / `Ctrl Alt G` |
| 全屏草稿本 / 终端+草稿本双栏并排 | `⇧ ⌘ E` / `⌥ ⌘ E` | `Ctrl Shift E` / `Ctrl Alt E` |
| 草稿本发送或仅插入（已绑定 vs 未绑定安全默认） | `⌘ Enter` / `⇧ ⌘ Enter` | `Ctrl Enter` / `Ctrl Shift Enter` |
| 打开收发箱（Unix） | `⇧ ⌘ I` | `Ctrl Shift I` |
| 命令块导航 / 复制命令或输出（OSC 133） | `⌘ ↑/↓` · `⇧⌥⌘ C/O` | `Ctrl Alt ↑/↓` · `Ctrl Shift Alt C/O` |
