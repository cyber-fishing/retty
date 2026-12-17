# Retty 品牌图标

## 设计概念

**Prompt Spark（`> ✦`）。**

主标志由两个简洁高对比的几何符号组成：

- 紫罗兰提示符 `>`：延续 Retty 默认强调色，一眼标识终端入口。
- 暖白四角星芒 `✦`：替代传统单调下划线，象征现代终端与 Agent 协作的活跃信号。
- 深空黑曜石圆角底板（macOS squircle 比例）：带微弱顶部高光倒角与克制环境泛光，兼顾大图质感与 16–32 px 小尺寸清晰度。

## 色彩

| 名称 | 色值 | 用途 |
| --- | --- | --- |
| Night obsidian | `#141624` – `#272B44` | 主底板纵向渐变 |
| Rune violet | `#B5A2FF` – `#765BFF` | 提示符 `>` 渐变与环境光晕 |
| Prompt white | `#FAF8FF` – `#D9D4EA` | 四角星芒 `✦` |
| Tray black | `#000000` | 单色透明托盘图标；macOS 作为模板图标自动适配明暗菜单栏 |

## 资产清单

| 文件 | 尺寸 / 格式 | 用途 |
| --- | --- | --- |
| `assets/icon.png` | `512 × 512` RGBA PNG | Linux `hicolor/512x512`、运行时窗口图标、README 展示 |
| `assets/icon-macos.png` | `1024 × 1024` RGBA PNG（居中 `824 × 824`） | macOS `.icns` 多尺寸生成（`scripts/bundle.sh`）与开发期 Dock 图标 |
| `assets/retty.ico` | 多尺寸 RGBA ICO（`16/24/32/48/64/128/256`） | Windows 任务栏、`Retty.rc` 与 MSI 安装包 |
| `assets/icon.svg` | 矢量 SVG（`128 × 128` viewBox） | Linux `hicolor/scalable/apps/retty.svg` 矢量图标 |
| `assets/tray.svg` | 单色矢量 SVG | 托盘图标矢量母版（`> ✦`） |
| `assets/tray-18.png` / `assets/tray-36.png` | `18 × 18` / `36 × 36` RGBA PNG | 托盘 1× / 2× 位图（`src/tray.rs` 内嵌） |
