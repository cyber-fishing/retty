# Retty 品牌图标

## 设计概念

**Prompt Spark（`< ✦ >`）。**

主标志采用严格左右与上下四向对称的极简几何组合：

- 镜像紫罗兰尖括号 `<` `>`：延续 Retty 默认强调色，以带微弱立体高光的双侧括号构成终端与代码工作区的边界框架。
- 暖白四角星芒 `✦`：居中坐落在括号中心，带柔和切面光影，象征现代终端与 Agent 协作的活跃信号。
- 深空黑曜石圆角底板（macOS squircle 比例）：带克制顶边倒角高光与低饱和环境泛光，兼顾大图质感与 16–32 px 小尺寸辨识度。

## 色彩

| 名称 | 色值 | 用途 |
| --- | --- | --- |
| Night obsidian | `#111321` – `#2B2E48` | 主底板纵向渐变 |
| Rune violet | `#D2C2FF` – `#765BFF` | 镜像括号 `<` `>` 渐变与环境光晕 |
| Prompt white | `#FFFFFF` – `#D2CCE6` | 居中切面四角星芒 `✦` |
| Tray black | `#000000` | 单色透明托盘图标；macOS 作为模板图标自动适配明暗菜单栏 |

## 资产清单

| 文件 | 尺寸 / 格式 | 用途 |
| --- | --- | --- |
| `assets/icon.png` | `512 × 512` RGBA PNG | Linux `hicolor/512x512`、运行时窗口图标、README 展示 |
| `assets/icon-macos.png` | `1024 × 1024` RGBA PNG（居中 `824 × 824`） | macOS `.icns` 多尺寸生成（`scripts/bundle.sh`）与开发期 Dock 图标 |
| `assets/retty.ico` | 多尺寸 RGBA ICO（`16/24/32/48/64/128/256`） | Windows 任务栏、`Retty.rc` 与 MSI 安装包 |
| `assets/icon.svg` | 矢量 SVG（`128 × 128` viewBox） | Linux `hicolor/scalable/apps/retty.svg` 矢量图标 |
| `assets/tray.svg` | 单色矢量 SVG | 对称托盘图标矢量母版（`< ✦ >`） |
| `assets/tray-18.png` / `assets/tray-36.png` | `18 × 18` / `36 × 36` RGBA PNG | 托盘 1× / 2× 位图（`src/tray.rs` 内嵌） |
