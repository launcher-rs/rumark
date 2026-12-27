# TUI 图片与 Mermaid 显示方案（调研）

> 状态：**仅调研与方案设计，尚未实施**（2026-12-27）。
> 触发：参考项目 `temp/ratatui-markdown`（celestia-island/ratatui-markdown 0.3.7）能在终端里显示图片和 Mermaid 图，评估 rumark 该如何做。
> 结论：rumark 基于 rgpui 而非 ratatui，不能直接复用 `ratatui-image` 或参考项目代码；但 `rgpui-tui` 已内置终端图形协议与图片光栅化，主要工作是打通 rumark 渲染层的降级分支与尺寸/回退策略。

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
  - `cargo tui`：`--no-default-features --features tui,export-pdf,export-docx,export-epub`，只启用 `rgpui-platform/tui-text`（无 KGP/iTerm2/Sixel），未启用 `mermaid-render`；
  - `cargo tui-graphics`：`--no-default-features --features tui-full,export-pdf,export-docx,export-epub`，有 KGP/iTerm2/Sixel 与 `mermaid-render`，但 **没有 `rgpui/svg`**（`gui` 关闭）；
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

### 阶段 2：Text 模式半块字符回退（覆盖 Windows Terminal / tmux）

目标：不依赖图形协议，在任意真彩色终端里也能看到图片与 Mermaid（对应 `ratatui-image` 的 Halfblocks）。

- 在 Text 模式下把图片转成「每格一个 `▀`」的元素：上半格用前景色、下半格用背景色，每个字符格覆盖 2 个垂直像素；宽度按字符格等比缩放。
- 实现方式二选一：
  - 逐格 `div().bg(bottom).text_color(top).child("▀")`：实现简单，但 80×20 的图就是 1600 个节点，大图需限制尺寸/行数；
  - 自定义 `Element` 直接 `paint_quad`（背景色）+ 绘制 `▀` 字形（前景色），节点少、性能好，但需要处理字形缓存与 Text 模式反查（`▀` 在 TUI 文本系统里应能正常反查为字符）。
- Mermaid 复用阶段 1 的 SVG 栅格化结果，走同一套半块渲染；纯 `tui` 构建无 `mermaid-render` 时仍显示源码。
- 备选：显式 `RGPUI_TUI_MODE=ansi` 让 rgpui-tui 整屏走半块像素模式（已可用），但整屏文字都会变成半块块状且不可选中，只适合作为手动开关，不建议默认。

### 阶段 3（可选）：纯文本 Mermaid 字符画

目标：像 ratatui-markdown 的 `mermaid` 模块一样，用 Unicode 框线输出可读、可选中、任何终端可用的图表。

- 不必另写解析器：rumark 已依赖 `mermaid-renderer`，可用 `parse_mermaid_strict` + `compute_layout` 得到 `Layout { kind, nodes, edges, subgraphs, width, height, diagram }`（节点/边都是像素坐标 + `TextBlock` 标签 + 形状/箭头信息）。
- 新增 `src/components/mermaid/text.rs`：
  - 选字符格比例（例如 8×16 px/格），按最大宽度缩放布局；
  - 节点画框（`┌─┐│└─┘` 或圆角），标签按 `unicode-width` 居中/换行；
  - 边按折线栅格化到网格（横竖线 + 拐角 + 箭头 `▼▶◀▲`），边标签占位避让；
  - 输出 `Vec<Line>`/带样式 span，由块渲染为多行文本（`div().flex_col()`），可配合主题色。
- 优先支持 flowchart/state/class（共用节点-边布局），再补 sequence/pie/gantt（`diagram: DiagramData` 里有各自的布局数据）。
- 工作量中等偏大（参考项目同类实现约 3700 行，含自研解析器；我们复用布局可少掉解析部分）；效果上限不如 SVG，但 Text 模式可读性远好于源码。

## 4. 终端支持矩阵（阶段 1 + 2 完成后）

| 终端 | 默认模式 | 阶段 1 后 | 阶段 2 后 |
| :--- | :--- | :--- | :--- |
| Kitty / WezTerm / Ghostty | Kitty / Hybrid | 真实图片 + Mermaid（像素） | 同左 |
| iTerm2（≥3.6.9） | Kitty / Hybrid | 真实图片 + Mermaid | 同左 |
| 旧 iTerm2 | Iterm2 | 真实图片 + Mermaid（PNG） | 同左 |
| mlterm / foot / Contour | Sixel | 真实图片 + Mermaid | 同左 |
| Windows Terminal / tmux / 未知终端 | Text | 占位 / Mermaid 源码 | 半块字符显示图片 + Mermaid |
| 显式 `RGPUI_TUI_MODE=ansi` | Ansi | 整屏半块（含图片/Mermaid） | 同左 |

## 5. 风险与注意事项

- **性能**：像素模式下 rgpui-tui 每帧把整屏 Scene 光栅化成 RGBA（`cols*cell_w × rows*cell_h`），图片越大、帧率越高开销越大；需限制单图最大行数/像素，并依赖 KGP 的 tile 差分缓存。Text 模式半块元素节点数也要设上限。
- **异步加载**：图片/SVG 是异步解码，首帧走 loading 占位；Mermaid 路径要补 `with_fallback`，避免失败留白。
- **字符格尺寸**：默认 10×20 是保守估计，KGP 终端可能拿不到真实 cell 尺寸；尺寸对齐依赖 `RGPUI_TUI_CELL` 校准，错位时图片会溢出或留白。
- **Text 模式语义**：rgpui-tui 的 Text 模式按设计只画字形，不能改框架行为（框架不随 rumark 发布，当前锁定 crates.io 1.9.2）；半块回退应在 rumark 侧用元素实现。
- **许可证**：参考项目为 SySL-1.0 且绑定 ratatui 类型，不复制代码、不引入 `ratatui-image`/`ratatui-markdown` 依赖。
- **定位**：`docs/ROADMAP.md` 目前把 TUI 定为轻量查看、不投入新功能；实施前需要同步调整该定位说明与 `AGENTS.md` 的 TUI 描述。

## 6. 验证计划（实施时）

- 纯函数单测：字符格尺寸换算（保持宽高比、上限裁剪、最小 1 行）、`RenderMode` → 是否像素输出的映射、Text 模式回退决策。
- 回归：`cargo fmt --check`、桌面与 TUI 两套 `clippy -D warnings`、`cargo test -p rumark`、`cargo tui` 冒烟（`RGPUI_TUI_MODE=text` 下 Mermaid 仍显示源码、不出现空白块）。
- 图形模式冒烟：`cargo tui-graphics` + `RGPUI_TUI_MODE=ansi RGPUI_TUI_ALLOW_NON_TTY=1` 抓输出，确认出现 `▀` 半块与图片区域；有条件时在 Kitty/WezTerm/iTerm2/Sixel 终端人工验证 `docs/image-sample.md` 与 `docs/mermaid-samples.md`。
- 实机 `RGPUI_TUI_MODE=ansi` 下检查窗口缩放、滚动裁剪、图片加载失败占位与 Mermaid 渲染失败回退。

## 7. 决策记录

- 2026-12-27：用户选择「先研究，写出方案，以后慢慢处理」。本文档只记录调研与方案，不修改代码；后续实施从阶段 1 开始。

---

相关文档：[`docs/TODO.md`](./TODO.md)、[`docs/ROADMAP.md`](./ROADMAP.md)、[`AGENTS.md`](../AGENTS.md)。
