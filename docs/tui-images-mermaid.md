# TUI 图片与 Mermaid 显示方案

> 状态：**阶段 1 + 阶段 2 + 阶段 3 已实施，并补齐默认构建的终端图形协议主动探测与 CJK 字体回退**（2026-12-28）。
> 触发：参考项目 `temp/ratatui-markdown`（celestia-island/ratatui-markdown 0.3.7）能在终端里显示图片和 Mermaid 图，评估 rumark 该如何做。
> 结论：rumark 基于 rgpui 而非 ratatui，不能直接复用 `ratatui-image` 或参考项目代码；但 `rgpui-tui` 已内置终端图形协议与图片光栅化，主要工作是打通 rumark 渲染层的降级分支与尺寸/回退策略。阶段 2 最终落在 `rgpui-tui` 的 Text 模式字符层（半块精灵渲染），而非 rumark 侧逐格元素。

## 1. 参考项目 ratatui-markdown 怎么做的

### 1.1 图片：库只给位置，应用用 `ratatui-image` 画

- `src/markdown/image.rs` 定义 `ImageResolver` trait：
  - `resolve(path) -> Option<image::DynamicImage>` 读取并解码图片；
  - `cell_dimensions(img, max_width, max_height) -> (width_cells, height_cells)` 把像素换算成终端字符格（默认按 9×18 px/格估算，示例里用终端真实字体尺寸覆盖）；
  - `fallback(path, alt)` 返回 `[image: label]` 占位文本。
- 解析结果 `MarkdownRenderOutput { lines, images }`：文本行里在图片位置预留空白行，`ImagePlacement { row, col, width_cells, height_cells, image, crop }` 记录位置与尺寸。
- 示例 `examples/image.rs` 负责真正绘制：
  - `ratatui_image::picker::Picker::from_query_stdio()` 探测终端，选 Kitty / iTerm2 / Sixel / Halfblocks（`▀` 半块字符）协议，探测失败回退 `Picker::halfblocks()`；
  - `picker.new_protocol(img, rect, Resize::Fit(None))` 生成协议数据，`f.render_widget(Image::new(proto), rect)` 画到字符格矩形；
  - 滚动时按可见字符格裁切图片（`crop_imm`），再为裁剪后的区域重建协议数据；
  - 用 `picker.font_size()` 获取字符格像素尺寸（失败回退 8×16），据此算 `pixel_to_cell` / `rows_to_pixel_height`。
- 关键点：**图片是真实位图**，不是字符画；Halfblocks 协议用 `▀` + 前景/背景色在任意真彩色终端里模拟 2 像素/格的垂直分辨率，所以 Windows Terminal 这类不支持图形协议的终端也能出图。

### 1.2 Mermaid：两条独立路径

1. **纯文本字符画**（`src/mermaid/*`，约 3690 行）：
   - 自带 pest 语法（`grammar.pest`）+ 解析 + 布局 + 渲染，覆盖 flowchart/graph、sequence、pie、gantt、state、class、quadrant、block 八类；
   - 输出带样式的 Unicode 框线 `ratatui::text::Line`（`constants/box_chars.rs`），用 `unicode-width` 处理 CJK 宽度；
   - 任何终端可用、文字可选中，但图表类型有限、超宽只能压缩/截断，观感受字符网格限制。
2. **Mermaid 当图片画**（`examples/mermaid_image.rs`）：
   - 用纯 Rust 的 `mermaid-rs-renderer` 0.3 生成 SVG（无外部 CLI）；
   - 用 `usvg` + `resvg` + `tiny-skia` 按终端字体高度栅格化：`cell_h = ceil(svg_h / font_h)`，`px_h = cell_h * font_h`，宽度按比例再取整到整字符格；
   - 结果作为普通 `DynamicImage` 走 1.1 的 `ratatui-image` 管线（通过 `RenderHooks::render_mermaid_image` 钩子注入）。

### 1.3 可复用性

- 许可证是 **SySL-1.0**（自定义「合成源许可证」），不是 Apache/MIT，且代码绑定 `ratatui` 的 `Line`/`Span`/`Style`；**不能直接复制代码或引入依赖**，只能借鉴设计（位置预留 + 字符格换算 + 协议选择 + 失败占位）。
- 示例依赖 `ratatui-image`、`mermaid-rs-renderer`、`usvg`/`resvg`/`tiny-skia`；rumark 已有 `mermaid-renderer`（自研渲染库）、`usvg`/`resvg`（导出用），不需要新增 Mermaid 依赖。

## 2. rumark / rgpui-tui 的现有能力

### 2.1 rgpui-tui 已实现终端图形协议

`rgpui-tui 1.9.2`（rumark 通过 `rgpui-platform` 使用）把 Scene 当帧缓冲，支持六种 `RenderMode`（`rgpui-tui/src/terminal.rs`）：

| 模式 | 输出 | 需要 feature | 能否画图片/Mermaid |
| :--- | :--- | :--- | :--- |
| `Kitty` | Kitty graphics protocol 直推 RGBA 帧 | `kgp` | 能（整屏像素） |
| `Hybrid` | KGP 图形层 + 真字符文本层叠加 | `kgp` | 能（图形层含图片，文字可选中） |
| `Iterm2` | OSC 1337 内联 PNG | `iterm2` | 能 |
| `Sixel` | Sixel DCS | `sixel` | 能 |
| `Ansi` | Unicode 半块 `▀` + 24-bit 真彩色 | 无（任何构建可用） | 能（整屏半块，文字不可选中） |
| `Text` | 纯真字符（可选中/复制） | 无 | **不能**：只反查字形精灵，非字形多色精灵被跳过 |

关键链路：

- `rgpui::elements::Img` 绘制时调用 `Window::paint_image`（`rgpui/src/window.rs`），把图片作为 `PolychromeSprite` 写入 Scene；
- `rgpui-tui/src/raster.rs::draw_polychrome_sprite` 在像素模式（Kitty/Iterm2/Sixel/Ansi 及 Hybrid 图形层）按 bounds/内容遮罩/圆角/透明度把图集里的 RGBA 像素混合进帧缓冲；
- `rgpui-tui/src/text_grid.rs::rasterize_text` 在 Text 模式只处理字形精灵（`atlas.glyph_for_tile` 有值才输出字符），图片精灵没有 GlyphId → 跳过；
- 图片加载走 `rgpui/src/elements/img.rs` 的 `ImageAssetLoader`：本地/远程/内嵌字节都能解码（png/jpeg/gif/webp/bmp/ico/pnm 始终可用；SVG 需要 `rgpui/svg` feature，由 `App::svg_renderer()` 用 usvg/resvg 栅格化，未启用时返回 `"SVG rendering is disabled: enable the rgpui/svg feature"`）。
- 坐标：TUI 下逻辑像素 = 物理像素，帧缓冲 = `cols × cell_w` × `rows × cell_h`；字符格尺寸来自 `RGPUI_TUI_CELL`、KGP ioctl 或默认 10×20（`rgpui-tui/src/metrics.rs`）。rumark 用 `src/theme/mod.rs::tui_cell_size()` 读取。

### 2.2 rumark 当前实现与问题

- 构建形态（`Cargo.toml` / `.cargo/config.toml`）：
  - `cargo tui`：`--no-default-features --features tui,export-pdf,export-docx,export-epub`，`tui` 启用 `rgpui-platform/tui`（编入 KGP/iTerm2/Sixel，不含桌面栈与 `rgpui/svg`），启动期由 `rgpui-tui::capabilities` 主动探测终端能力；
  - `cargo tui-graphics`：`--no-default-features --features tui-full,export-pdf,export-docx,export-epub`，在默认 TUI 基础上额外启用 `rgpui/svg` + `svg-raster-images` 供 Mermaid SVG 栅格化；
  - `cargo tui-full`：默认特性 + `tui-full`，有 `gui`（含 `rgpui/svg`、`rgpui/svg-raster-images`、`mermaid-render`）与图形协议。
- `src/components/block/render.rs::render_image_content` 开头 `if cfg!(feature = "tui")` **无条件**返回单行 `[图片: alt]` 占位，图形终端里也从不调用 `img()`。
- `render_mermaid_source`：
  - 纯 `tui` 构建无 `mermaid-render` → 显示围栏源码（预期降级）；
  - `tui-graphics` / `tui-full` 走 `render_mermaid_source_rendered`：`render_mermaid_svg_for_display` 生成缓存 SVG，再 `img(path).w(px(display_width)).h(px(display_height))`。存在三个问题：
    1. **Text 模式空白**：Windows Terminal（`WT_SESSION`）、tmux/screen、探测不确定的终端默认都是 Text 模式，`img()` 不会被画，块里只剩空白（源码也不显示）；
    2. **`tui-graphics` 无法加载 SVG**：未启用 `rgpui/svg`，`img(svg)` 异步加载失败且该路径没有 `with_fallback` → 同样空白；
    3. **尺寸按桌面 px 口径**：`render_mermaid_svg_for_display` 用 `viewport_width`（TUI 下是 cols×cell_w）判断 900px 窄屏阈值，展示尺寸未吸附字符格，宽终端下简单图按 1:1 可能偏小。
- 表格内图片、本地/远程/data URI 图片都走 `render_image_content`，修一处即可统一覆盖。

## 3. 建议方案（分阶段）

### 阶段 1：打通 rgpui-tui 图形协议（改动小，优先）

目标：在 Kitty / WezTerm / Ghostty / iTerm2 / Sixel 终端里，`tui-graphics` 或 `tui-full` 能显示真实图片与 Mermaid 渲染图；Text 模式保持占位/源码回退。

1. **运行时能力判断**（新增在 `src/theme/mod.rs` 或 `src/components/block/render.rs` 内）：
   ```rust
   #[cfg(all(feature = "tui", not(target_os = "android")))]
   pub(crate) fn tui_pixel_output_enabled() -> bool {
       !matches!(
           rgpui_platform::detected_render_mode(),
           rgpui_platform::RenderMode::Text
       )
   }
   ```
   - `detected_render_mode()` 受编译期 feature 门控：纯 `tui` 构建下 Kitty/Iterm2/Sixel 会自动退化为 Text，但显式 `RGPUI_TUI_MODE=ansi` 仍可用（半块模式）；
   - `Ansi` 也算像素输出（半块），与 `ratatui-image` 的 Halfblocks 等价。
2. **feature 调整**：`tui-full = ["tui", "rgpui-platform/tui", "rgpui/svg", "rgpui/svg-raster-images"]`。这样 `tui-graphics`（`--no-default-features --features tui-full,...`）也能栅格化 SVG/Mermaid；纯 `tui` 仍不引入 usvg/resvg（保持最小体积）。`tui-full` 本已通过默认 `gui` 启用 svg，此改动无额外影响。
3. **图片渲染**（`render_image_content`）：
   - 仅当 `cfg!(feature = "tui") && !tui_pixel_output_enabled()` 时走现有单行占位；
   - 其余情况走现有 `img()` 路径（`runtime.resolved_source`、`with_fallback`、`with_loading` 复用），但 TUI 下按字符格对齐尺寸：
     ```
     (cell_w, cell_h) = tui_cell_size()
     max_cols = floor(available_width_px / cell_w)   // 或 max_width 对应 px
     max_rows = floor(max_height_px / cell_h)
     nat_cols = ceil(img_w / cell_w)
     cols = min(nat_cols, max_cols)
     rows = ceil(img_h * cols * cell_w / img_w / cell_h)  // 保持宽高比
     rows = clamp(rows, 1, max_rows)
     px_w = cols * cell_w; px_h = rows * cell_h
     ```
     给 `img()` 设确定 `w(px(px_w)).h(px(px_h))`，`object_fit(ObjectFit::Contain)` 保持不变；加载/失败占位在 TUI 下用单行文本（保持块高整数格）。
   - 行内/表格图片若尺寸太小可只显示占位或最小 1 行，避免碎片化。
4. **Mermaid 渲染**（`render_mermaid_source` / `render_mermaid_source_rendered`）：
   - TUI 且不支持像素输出时，直接显示源码（与纯 TUI 降级一致，不再留白）；
   - 支持像素输出时继续走 SVG 缓存 + `img()`，但：
     - `mermaid_display_scale` 把 `cfg!(feature = "tui")` 视同窄屏分支：按可用宽度等比缩放（下限 `MERMAID_MIN_FIT_SCALE` 0.4，上限 `MERMAID_MAX_SCALE` 1.75 或 TUI 取 1.2）；
     - `display_width/height` 再吸附字符格：`cols = ceil(w/cell_w)`、`rows = ceil(h/cell_h)`，用 `cols*cell_w × rows*cell_h` 作为 `img` 尺寸，居中显示；
     - 给 `img()` 补 `with_fallback`（或在上层失败时回退源码），避免 SVG 加载失败留白。
5. **文档与提示**：Text 模式下图片显示 `[图片: alt]`；可在占位文案或 README 注明「终端需支持 Kitty/iTerm2/Sixel 图形协议，或设置 `RGPUI_TUI_MODE=ansi` 使用半块模式；请用 `cargo tui-graphics` / `cargo tui-full` 构建」。

### 阶段 2：Text 模式半块字符回退（已实施，覆盖 Windows Terminal / tmux）

目标：不依赖图形协议，在任意真彩色终端里也能看到图片与 Mermaid（对应 `ratatui-image` 的 Halfblocks）。

- **实际实现**：在 `rgpui-tui/src/text_grid.rs::paint_halfblock_sprites`（Text 模式 `include_borders` 分支）里把 `PolychromeSprite` 采样为「每格一个 `▀`」：上半格前景色、下半格背景色，每格取上下两个垂直采样点；按 `content_mask`、圆角 SDF、不透明 Quad 遮挡顺序裁剪，且字形层晚于半块层绘制，上层文字仍可覆盖图片。比 rumark 侧逐格元素方案性能更好，也自动覆盖所有 `img()` 来源（本地/远程/data URI/Mermaid SVG/表格内图片）。
- 变更已推送到 `launcher-rs/rgpui.git` main（rumark 通过 git 源引用）；本机联调可直接 `python .cargo/rgpui-source.py path`，提交/发布前 `python .cargo/rgpui-source.py git`。
- rumark 侧已解除 `render_image_content` 在 Text 模式的强制 `[图片: alt]` 占位，统一走 `img()`：像素模式按图形协议输出位图，Text 模式由 `rgpui-tui` 采样成 `▀` 半块；字符格对齐与单行加载/失败占位在 TUI 下统一生效。
- Mermaid 像素模式复用阶段 1 的 SVG 栅格化结果，Text 模式走阶段 3 的字符画；纯 `tui` 且无 `mermaid-render` 的手动最小构建仍显示源码。
- 备选：显式 `RGPUI_TUI_MODE=ansi` 让 rgpui-tui 整屏走半块像素模式（已可用），但整屏文字都会变成半块块状且不可选中，只适合作为手动开关，不建议默认。

### 阶段 3：纯文本 Mermaid 字符画（已实施）

目标：像 ratatui-markdown 的 `mermaid` 示例一样，用 Unicode 框线输出可读、可选中、任何终端可用的图表。

- **实际实现**：`src/components/mermaid/text.rs` 用 `mermaid_renderer::parse_mermaid_strict` 拿 `Graph`（节点、边、方向、子图），**按字符格重新分层布局**（不复用像素坐标的 `compute_layout`，避免中文标签被像素缩放挤压）：
  - Kahn 分层（环路节点放末层），纵向按层、横向按列；横向图自动收紧标签折行宽度（16→12→8）与列间距，尽量在终端宽度内完整显示；
  - 节点按 `NodeShape` 画直角/圆角框，标签按 CJK 全角宽度居中/折行（宽字符第二列标记 `continuation`，不插空格）；
  - 每层节点在视口内水平居中，分叉/会合点按目标列有序共用横线与 `┴`/`┬`，与 ratatui-markdown 同构；
  - 所有边先栅格化进共享格集合（半开区间 + 显式端点），再按四邻统一解析为 `─│┌┐└┘├┤┬┴┼`，避免共享拐角出现伪三通或成串 `┼`；`▼`/`▶` 箭头单独覆盖终点；
  - 边标签按「同分叉点多目标有序分配左右」放在主干两侧或横线上方，仅在空白且非边格处落笔，不压线、不与节点框重叠；无标签虚拟节点补 `●`/`◎`/`◆` 符号代替空框；
  - 输出 `Vec<Vec<AsciiSpan>>`（`BoxBorder`/`Box`/`Edge`/`Label`/`Muted` 五类色调），由 `Block::render_mermaid_tui_ascii` 拼成逐行 `div()`：框线、连线与箭头用 `theme.foreground` + 粗体（不能用 `theme.accent`，它是悬停背景色，浅色主题下近乎白色导致线条隐形），边标签用 `theme.accent_foreground` + 粗体；窄屏超宽由 `overflow_x_scrollbar()` 兜底。
- 入口：`components/block/render.rs::render_mermaid_source` 在 `feature = "tui"` 且 `!tui_pixel_output_enabled()` 时优先调用字符画；解析失败、节点/边过多或不支持的图类型回退源码面板。像素模式不受影响。
- 按 `DiagramKind` 分流：`flowchart` / `state` / `class` / `er` / `journey` / `gantt` / `mindmap` / `sequence` 等产出 `nodes + edges` 的图走通用 `render_flowchart_ascii`；`timeline` / `gitGraph` / `xychart-beta` / `quadrantChart` / `pie` 走专用字符画：
  - Timeline：竖向主轴 `●` + 分组标题 `━` + 圆角事件框（事件按 CJK 宽度折行）；
  - GitGraph：分支泳道 + 顶部完整中文分支名图例 + `●`/`◉`/`✕` 提交点 + 新分支/合并折线（`merge X tag:` 时用 `message` 兜底解析源分支）；
  - XYChart：等分刻度坐标轴 + `▒`/`░` 柱状 + `●`/`◆` 折线（两端短斜过渡）+ 图例；
  - Quadrant：十字轴与四象限标签 + `◆` 编号散点 + 下方完整图例（轴标签与横线留空不重叠）；
  - Pie：按占比的水平比例条 + 数值/百分比。
  - `docs/mermaid-samples.md` 全部 28 个样张均输出字符画，无源码回退。
- 单测（TUI feature 下）：`components::mermaid::text::tests` 11 个用例覆盖中文标签宽度、箭头与边标签、超宽横向图、虚拟节点符号、TD 对称分叉/会合与居中、timeline、gitGraph、xychart、quadrant、pie 与不支持图回退。

## 4. 终端支持矩阵（阶段 1 + 2 完成后）

| 终端 | 默认模式 | 阶段 1 后 | 阶段 2 后 |
| :--- | :--- | :--- | :--- |
| Kitty / WezTerm / Ghostty | Kitty / Hybrid | 真实图片 + Mermaid（像素） | 同左 |
| iTerm2（≥3.6.9） | Kitty / Hybrid | 真实图片 + Mermaid | 同左 |
| 旧 iTerm2 | Iterm2 | 真实图片 + Mermaid（PNG） | 同左 |
| mlterm / foot / Contour | Sixel | 真实图片 + Mermaid | 同左 |
| Windows Terminal 1.22+（开启 Sixel） | 探测 DA1 → SixelHybrid | 真字符正文 + 图片区域 Sixel 真实位图 | 同左 |
| tmux / screen / 无应答未知终端 | Text | 占位 / Mermaid 源码 | 字符画 Mermaid + 半块图片（`▀`） |
| 显式 `RGPUI_TUI_MODE=ansi` | Ansi | 整屏半块（含图片/Mermaid） | 同左 |

> 2026-12-28 补充：Windows Terminal 没有 KGP，Sixel 能力也没有可靠环境变量，原先 `WT_SESSION` 一律判 Text，导致默认 `cargo tui` 只能用 `▀` 半块（约 55×35 采样点，照片明显发糊），而 `ratatui-markdown` 通过 `Picker::from_query_stdio()` 的 `CSI c` 探测命中 Sixel，直接输出真实位图。现 `rgpui-tui::capabilities` 在启动期发送 Kitty 查询 + DA1 + `CSI 16 t` + DSR（150ms 超时、临时 raw mode），命中 Sixel 选 `RenderMode::SixelHybrid`、命中 KGP 选 `Hybrid`，并采信 `CSI 16 t` 的字体像素尺寸；`TuiTextSystem` 增加 CJK 回退字体（微软雅黑 / 苹方 / Noto CJK），像素模式下中文不再显示方框。可用 `RGPUI_TUI_MODE` 显式覆盖，`RGPUI_TUI_PROBE=0` 关闭主动探测。整屏 Sixel（`RGPUI_TUI_MODE=sixel`）实测导致编辑卡顿、菜单/状态栏被终端缩放裁切且光标不可见，因此 `SixelHybrid` 只把位图精灵区域用 Sixel 输出，正文/菜单/状态栏保持终端真字符与脏格 diff，输出量从每帧 ~460KB 降到图片静止时 0。

## 5. 风险与注意事项

- **性能**：像素模式下 rgpui-tui 每帧把整屏 Scene 光栅化成 RGBA（`cols*cell_w × rows*cell_h`），图片越大、帧率越高开销越大；需限制单图最大行数/像素，并依赖 KGP 的 tile 差分缓存。Text 模式半块元素节点数也要设上限。
- **异步加载**：图片/SVG 是异步解码，首帧走 loading 占位；Mermaid 路径要补 `with_fallback`，避免失败留白。
- **字符格尺寸**：默认 10×20 是保守估计，KGP 终端可能拿不到真实 cell 尺寸；尺寸对齐依赖 `RGPUI_TUI_CELL` 校准，错位时图片会溢出或留白。
- **Text 模式语义**：半块回退已合入 `rgpui-tui` 的 Text 模式字符层（`paint_halfblock_sprites`），仅限 Text 模式生效；Hybrid 模式仍由 KGP 图形层画真实像素、字符层输出真字符，两者不会叠加重复。rumark 现已切换为 rgpui git 源，不再锁定 crates.io 版本。
- **许可证**：参考项目为 SySL-1.0 且绑定 ratatui 类型，不复制代码、不引入 `ratatui-image`/`ratatui-markdown` 依赖。
- **定位**：TUI 仍定位轻量查看与纯文本编辑，图片与 Mermaid 显示已补齐到可用水平，不继续投入重型交互功能。

## 6. 验证结果

- 纯函数单测：`components::mermaid::text::tests` 11 个用例（中文全角框线、箭头/边标签、超宽横向图、虚拟节点符号、TD 对称分叉/会合与居中、timeline/gitGraph/xychart/quadrant/pie、不支持图回退）；`tui_cell_aligned_image_size_keeps_aspect_and_bounds`、`rgpui-tui` 半块采样单测。
- 回归：`cargo fmt --check`、桌面与 `cargo tui` / `cargo tui-graphics` 三套 `clippy -D warnings`、`cargo test -p rumark` 全通过。
- Text 模式冒烟：`RGPUI_TUI_MODE=text` 打开 `docs/mermaid-samples.md` 输出 Unicode 框线字符画（含中文标签、箭头、连线标签），打开 `docs/image-sample.md` 输出 `▀` 半块位图。
- 图形模式冒烟：`RGPUI_TUI_MODE=ansi` 下图片与 Mermaid SVG 栅格化出图；有条件时在 Kitty/WezTerm/iTerm2/Sixel 终端人工验证 `docs/image-sample.md` 与 `docs/mermaid-samples.md`。

## 7. 决策记录

- 2026-12-27：用户选择「先研究，写出方案，以后慢慢处理」。本文档只记录调研与方案，不修改代码；后续实施从阶段 1 开始。
- 2026-12-28：实施阶段 1 + 2。rgpui 改用 GitHub git 源（`branch = "main"`）；本地联调用 `python .cargo/rgpui-source.py path` 切到 `../rgpui` path 源，推送 rgpui main 后用 `python .cargo/rgpui-source.py git` + `cargo update -p rgpui` 切回并更新锁文件。阶段 2 从「rumark 侧逐格元素」改为「rgpui-tui Text 模式字符层半块采样」，避免元素爆炸并覆盖所有图片来源。
- 2026-12-28：实施阶段 3。对比参考项目 `temp/ratatui-markdown` 的 `examples/mermaid` 纯文本字符画效果后，采用基于 `mermaid-renderer` `Graph` 的字符格分层布局，避免整屏 `ansi` 半块模式中文糊成黑块的问题；同时解除 rumark 侧 Text 模式对 `img()` 的强制占位，让普通图片走 `▀` 半块回退。
- 2026-12-28：按用户反馈修复「箭头线条不明显 / 框中不明显」，并用 `temp/ratatui-markdown/examples/mermaid.rs` 的通用模板做同内容对比：连线颜色原来误用 `theme.accent`（悬停背景色，浅色主题近白），改为 `theme.foreground` + 粗体；边标签改 `accent_foreground` + 粗体并避让节点/边格；虚拟节点补 `●`/`◎`/`◆`；引入全局半开区间边格 + 四邻字符解析与每层居中，使 flowchart TD 的分叉/会合与参考项目同构，并额外支持 CJK 宽度、紧凑折行与横向滚动。
- 2026-12-28：按用户反馈补齐文档下半部分未渲染的图型：`render_graph_ascii` 先按 `DiagramKind` 分流，新增 timeline / gitGraph / xychart-beta / quadrantChart / pie 五种专用字符画；象限图不再被误当成普通节点图画成竖排方框，gitGraph 支持带 tag 的 merge 连线与中文分支名，`docs/mermaid-samples.md` 28 个样张全部有字符画输出。
- 2026-12-28：按用户反馈优化 `docs/image-sample.md` 的 TUI 观感：`rgpui-tui::paint_halfblock_sprites` 从单点采样改为半格区域平均（消除白色文字 ClearType 彩边被采成紫/橙噪点，抗锯齿笔画变为平滑浅色轮廓）；TUI 入口在未显式设置 `RUST_LOG` 时默认关闭 `rgpui::asset_cache` 的 error 日志，避免样例中的缺失文件 / 404 图片与整段 HTML 响应体刷满终端滚动区。
- 2026-12-28：继续解决「图片中的文字都是马赛克」——曾改为默认 **Braille 2×4 子像素**（U+2800–U+28FF）并让 Text 模式固有尺寸图片默认放大 2×（`RGPUI_TUI_IMAGE_SCALE=1..4`）；该模式对纯色底大号白字（`docs/assets/*.png` 的 "160x100"）有帮助。
- 2026-12-28：用同一张 `C:/code/ratatui-markdown/examples/demo.webp` 与 ratatui-markdown Halfblocks 效果对照，Braille 的格内二值化把照片渐变与细节打成斑驳点阵，观感明显不如参考项目；**默认改回 `▀` 双色半块**（与 `ratatui-image` Halfblocks 等价，保留完整 RGB 与平滑渐变），Braille 保留为 `RGPUI_TUI_IMAGE_MODE=braille` 可选项，`RGPUI_TUI_IMAGE_MODE=halfblock` 仍兼容旧设置。默认 2× 放大保留，使小图文字与照片细节都能兼顾。
- 2026-12-28：与 `ratatui-markdown` 实测截图对照发现差距根因不是半块采样算法，而是参考项目命中了 Windows Terminal 的 Sixel 像素协议、rumark 默认 `cargo tui` 却因 `WT_SESSION` 强制 Text 且未编入图形协议。改为 `tui = ["rgpui-platform/tui"]` 并在 `rgpui-tui` 增加 stdio 能力主动探测 + CJK 回退字体，`cargo tui-run` 即可在支持 Sixel/KGP 的终端直接输出真实位图，不支持时仍走 Text 半块字符画。
- 2026-12-28：整屏 Sixel 在 Windows Terminal 上虽修好了图片，但编辑体验严重退化（每帧 ~460KB 重绘、菜单/状态栏被缩放裁切、文字偏小、光标不可见）。新增 `RenderMode::SixelHybrid` 作为 Sixel 终端默认模式：正文/菜单/状态栏走终端真字符 + 脏格 diff，仅图片精灵矩形用 Sixel 输出（只重编码变化区域），与 `ratatui-markdown` 的「字符层 + 图片区域 Sixel」架构一致。
- 2026-12-28：继续优化打字流畅度。`SixelHybrid` 原实现每帧都对 1200×600 全屏做 `rasterize_graphics`（无图也需 25ms、有图 35ms，超过 33ms 帧间隔导致按键处理被占满），且 `render_char_frame` 每次属性切换都用 `execute!` 触发一次 stdout flush。改为：① `Framebuffer` 支持逻辑全屏坐标 + 紧凑裁剪区存储，SixelHybrid 只光栅化图片矩形并集；② 以与裁剪区相交的图元签名缓存静止图片 RGBA（`Arc<Vec<u8>>` 零拷贝传递）；③ 字符层全程 `queue!` + 单帧末尾一次 flush；④ 主循环批量排空输入事件再合并绘制。实测帧 `draw` 耗时：35ms → 2ms（有静止图片）、25ms → 0.2ms（无图），输出量不变（446KB / 1 个 Sixel 帧）。可用 `RGPUI_TUI_PROFILE=1` 打印每帧 `draw` 耗时诊断。
- 2026-12-28：修复「启动后空白、必须按一次回车才进入 TUI」。`capabilities.rs` 原先用 `crossterm::event::poll()` + 阻塞式 `io::stdin().read()` 读取终端查询应答，Windows 控制台在焦点/鼠标事件时也会唤醒 poll，而 cooked 模式下的 `read()` 会一直等 Enter；探测期间反复 `enable_raw_mode`/`disable_raw_mode` 还与 crossterm 事件状态错位。现把 raw mode 与输入捕获提前到 `TuiPlatform::new`（在 `FrameSink::spawn` 之前开启，由 `_input` RAII 持有到退出），探测不再切换模式；Windows 分支改用 `crossterm::event::read()` 非阻塞收集 `KeyCode::Char`/`Esc` 还原应答字节，Unix 分支保留 raw mode 下的 stdin 读取。PowerShell 真控制台冒烟测试确认启动立即输出首帧、无需回车。
- 2026-12-28：修复上述启动修复引入的「图片质量下降」——Windows 分支临时用 `crossterm::event::read()` 收集 `KeyCode::Char` 还原应答，但 ConPTY 的 VT 转义序列经 crossterm 虚拟键码/键盘布局映射后 ESC 等控制字节会丢失，DA1 解析不到 Sixel 参数，自动退回 Text 半块字符画。改为 Windows 专用 `PeekConsoleInputW` + `ReadConsoleInputW` 非阻塞读取 `KEY_EVENT.uChar.UnicodeChar` 原样还原应答字节（`rgpui-tui` 的 Windows 依赖额外开启 `Win32_System_Console`），既非阻塞又不丢转义字节。设置 `RGPUI_TUI_DEBUG=1` 可在 stderr 打印探测应答与结果，用于确认终端是否报告 Sixel。
- 2026-12-28：加固 TUI 下右侧滚动条的鼠标拖动。`editor-scrollbar-thumb` 原热区仅 6px 宽、上下无余量，而终端鼠标坐标按字符格中心量化（步进通常 10×20px），容易点不中；TUI 构建下把热区横向/纵向各放宽 10px（视觉滑块不变），并同步扩大 `scrollbar_hit_bounds` 避免误建选区。窗口级 `MouseMoveEvent` 监听去掉 `event.dragging()` 前置条件，改由 `scrollbar_drag.is_some()` 守卫，避免终端拖动中 pressed_button 丢失时中断跟随。另加 `RGPUI_TUI_MOUSE_DEBUG=1` 打印鼠标事件用于诊断。
- 2026-12-28：用户确认拖动可用后继续优化：TUI 构建在滑块之下增设全高轨道热区（`editor-scrollbar-track`），点击滑块以外的轨道即可把滑块中心对齐点击处跳转并进入拖动；`scrollbar_hit_bounds` 在 TUI 下覆盖整条轨道，避免轨道点击误建选区；桌面端行为不变。
- 2026-12-28：修复「图片可以了，但 Mermaid 图片不显示」。启用 `SixelHybrid` 后 `tui_pixel_output_enabled()` 为真，`render_mermaid_source` 走 `render_mermaid_source_rendered` 生成展示 SVG 并交给 `img()`；但 `cargo tui` 未启用 `rgpui/svg`，`SvgRenderer::render_single_frame` 返回 `SVG rendering is disabled`，触发 `render_tui_image_text_placeholder("", ...)` 空占位，图区域看似空白。新增 `components/mermaid::tui_mermaid_png_cache`，复用导出侧 `export::mermaid::svg_to_png_bytes`（resvg 0.48 + 系统字体库，中文标签正常）按 2× 栅格化为同名 `.png` 缓存，再交给 `img()` 走 Sixel/KGP；无导出栅格化能力的最小 TUI 构建则退回 Unicode 字符画。实测 `RGPUI_TUI_MODE=sixel-hybrid` 打开含嵌套 subgraph 的 Mermaid 文档生成 71KB PNG 并输出真实 Sixel 图形，中文标签、菱形/圆柱/曲面节点与连线均清晰。

---

相关文档：[`docs/TODO.md`](./TODO.md)、[`docs/ROADMAP.md`](./ROADMAP.md)、[`AGENTS.md`](../AGENTS.md)。
