# Retty 品牌图标

## 设计概念

**Prompt / 提示符。**

主符号只保留终端的 `>_`：

- 紫罗兰 `>` 是 Retty 的默认强调色，也是清晰的终端入口。
- 暖白 `_` 是等待输入的光标，没有额外装饰。
- 深靛蓝圆角底板与夜幕主题一致；不使用渐变、阴影、描边或文字。

视觉语言与 Pica 的 `>#` 图标同属一个产品系列：深色底、少量圆角笔画和一个高对比符号。Retty 不再把 R、分屏切口和持续会话斜笔叠在同一个图标里。

## 色彩

| 名称 | 色值 | 用途 |
| --- | --- | --- |
| Night ink | `#171925` | 主底板 |
| Prompt white | `#F4F2F8` | 光标 |
| Rune violet | `#B5A2FF` | 提示符，对应默认强调色 |
| Tray black | `#000000` | 单色透明托盘位图；macOS 作为模板图标 |

## 文件

- `icon.svg`：主图标的矢量母版。
- `icon.png` 为 512 × 512 RGBA，供 Linux 等平台使用。
- `icon-macos.png` 在 1024 × 1024 的透明画布中居中保留 824 × 824 的原始标志，用于独立程序和多尺寸 `.icns`。启用 `.app` 时由系统读取包内图标，启动时保持相同尺寸。
- `tray.svg`：同一符号的单色、透明矢量版本。
- `tray-18.png` / `tray-36.png`：托盘的 1× / 2× RGBA 位图。

更新视觉时先修改 SVG，再同步生成 PNG。图标最小显示尺寸为 16 px；小尺寸仍只使用 `>_`，不添加产品名或其他装饰。


可通过 librsvg 从相同母版导出 macOS 构建素材。

```sh
rsvg-convert --width 824 --height 824 --page-width 1024 --page-height 1024 --left 100 --top 100 assets/icon.svg -o assets/icon-macos.png
```
