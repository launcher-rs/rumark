# Rumark（茹墨）

[![CI](https://img.shields.io/github/actions/workflow/status/launcher-rs/rumark/ci.yml?branch=main&label=CI)](https://github.com/launcher-rs/rumark/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/launcher-rs/rumark?label=Release)](https://github.com/launcher-rs/rumark/releases)
[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE-APACHE)

基于 [`rgpui`](https://crates.io/crates/rgpui) 1.9.2 的块式 Markdown 编辑器：渲染态所见即所得编辑与 Markdown 源码编辑两种模式。覆盖 Windows / Linux 桌面、Android、Web/WASM 与纯文本终端（TUI），共用 Markdown 格式与导入 / 导出管线；Web 端为独立 DOM 编辑器。

> 关于名称：主品牌为 **Rumark**，中文名 **茹墨**（曾用名「拾墨」，因同名项目太多而更换）。「茹」有含、吸纳之义，如「茹古涵今」；「茹墨」即含墨纳文，与编辑器的气质相合，又同音「如墨」，取落笔如墨的诗意。

> 当前发布与真机验证以 Windows 桌面、Android 和 Web 为主；Linux 可从源码构建，CI 在 Ubuntu 上执行 `fmt` / `clippy`、TUI 构建、Android 库检查和 Web 部署。TUI 为实验性纯文本形态，受终端字符网格限制，整体效果并不好，仅适合轻量查看与纯文本编辑。

## 快速开始

前置要求：Rust 2024 edition（≥ 1.85）、Cargo。桌面端需要 `rgpui` 桌面后端的平台原生依赖；Web 构建另需 `wasm32-unknown-unknown` target 与 `trunk`；Android 打包与 Windows 安装包使用 `rgpui` CLI。

```sh
cargo run -p rumark -- [FILES...]
```

- 不带参数打开空文档；传入多个文件时首个文件打开窗口，其余文件在同一窗口以标签页打开。
- 常用参数：`--help/-h`、`--version/-v`、`--detach/-d`（仅 macOS 生效，其他平台忽略）、`--control-channel`（需 `automation` feature）；无界面导出见下方「命令行导出」。
- 渲染回归验证：用 `docs/render-sample.md` 打开（覆盖 CommonMark + GFM 扩展、嵌套与边界用例）。

### 平台与构建差异

| 平台 | 入口 / 产物 | 构建命令 | CI 覆盖 | 主要差异 |
| :--- | :--- | :--- | :--- | :--- |
| Windows 桌面 | 单文件 EXE / 安装包；带右键菜单、文件关联与内嵌图标 | `rgpui windows build --release`；临时验证可用 `cargo build -p rumark --release` | `fmt` + `clippy`，不产出安装包 | 唯一提供 Windows 系统集成与发布包的桌面形态 |
| Linux 桌面 | 从源码编译的可执行文件 | `cargo build -p rumark --release`（需 X11 / Wayland / ALSA / udev 等原生依赖） | 同 `lint` job，仅静态检查，不产出 Linux 包 | 不做安装包和系统集成，依赖本机桌面库 |
| Android | arm64 APK | `rgpui android build --profile size` / `rgpui android build --release` | `cargo ndk -t arm64-v8a check --lib`，不打包 APK、不跑真机 | 触摸优先 UI、SAF 文件保存，无桌面工作区文件树 |
| Web / WASM | GitHub Pages 站点，独立 DOM 编辑器 | `trunk build --no-default-features`；发布见下方 CI 命令 | `lint` 全绿后仅 `main` push 自动部署 Pages | 不走 `rgpui` canvas；Mermaid 为按需 chunk；有 tab / 草稿 / 源码分栏 |
| TUI | 终端纯文本程序，产物隔离在 `target/tui` | `cargo tui` / `cargo tui-run -- [FILES...]` | `cargo tui` 构建 | 实验性，整体效果并不好：不编 GUI / 语法高亮，保留 PDF / DOCX / EPUB / HTML 导出；表格、图片、公式与主题显示弱，无原生文件对话框，仅单窗口，不建议作为主力 |

```sh
# Windows 桌面发布包
rgpui windows build --release

# Linux 桌面源码构建（需桌面原生依赖）
cargo build -p rumark --release
cargo build -p rumark --profile size

# TUI（自动探测终端图形协议；不支持时回退 Text 半块字符）
cargo tui
cargo tui-run -- [FILES...]

# Web / WASM（独立 DOM 编辑器，产物在 dist/）
trunk build --no-default-features
rgpui web doctor
rgpui web build --release --profile size
# CI 发布命令（Pages 子路径必须带完整 public-url）
trunk build --release --cargo-profile size --no-default-features \
  --public-url "https://launcher-rs.github.io/rumark/"

# Android（产物在 target/android/）
rgpui android build --profile size
rgpui android build --release
```

Web 版由 CI 自动部署到 GitHub Pages（`https://launcher-rs.github.io/rumark/`）：推送到 `main` 且 lint 检查全绿后触发，PR 不部署。首次使用需在仓库 Settings → Pages → Source 选「GitHub Actions」；CI 构建带 `--public-url` 保证 JS / WASM 资源引用指向 Pages 子路径。

## 特性

### 桌面端

- **块模型**：Markdown 结构表示为可编辑块，结构清晰、可控、可扩展，无预览窗同步循环。
- **双编辑模式**：渲染态所见即所得编辑 + Markdown 源码编辑。
- **工作区与大纲**：左侧文件树、跨文件搜索与结果定位、右侧独立大纲面板与标题跳转。
- **自动保存与崩溃恢复**：编辑停顿后自动把未保存内容写入应用私有草稿目录，保存成功或主动放弃时清除；若程序异常退出，下次启动会提示恢复草稿（恢复后需重新保存）。
- **查找替换**：支持区分大小写、全词匹配与逐个 / 全部替换。
- **专注模式 / 打字机模式**：`Ctrl+Shift+F` 隐藏外围 UI 只留正文、`Ctrl+Shift+Y` 让光标行保持在视口中央；`Esc` 退出专注模式。
- **排版调节**：偏好设置 → 排版 中用滑块调整编辑区宽度（60%–140%）、正文行距（1.2–2.4）与正文字号（12–22 px），并可选择界面字体；拖动即时预览，保存后持久化。
- **快速打开**：`Ctrl+P` 打开工作区搜索，可按文件名或内容定位文档（Web 端按文件名模糊筛选已打开的文档）。
- **Front Matter**：识别文档开头的 YAML Front Matter 并保留原文，常规视图显示为字段面板，可增删顶层字段，编辑正文后保存不改写元数据；导出 HTML / PDF / DOCX / EPUB 与「复制排版」时自动跳过元数据。
- **导入 HTML / Word**：通过「文件 → 导入 HTML 为 Markdown」「文件 → 导入 Word 为 Markdown」或直接拖入 `.html` / `.htm` / `.docx` 文件，将网页、邮件或 Word 文档转换为可编辑 Markdown，覆盖标题、段落、列表（含嵌套与任务列表）、引用、代码块、行内样式、链接、图片（内嵌为 base64）与表格。
- **主题与语言包**：内置 `rumark` / `rumark-light` 两套默认主题，并打包 rgpui 提供的 37 套精选主题（Catppuccin、Gruvbox、Tokyo Night、Solarized 等），可直接在「主题」菜单与偏好设置中切换；也支持导入自定义主题 / 语言配置（`.json` / `.jsonc`），缺失字段回退到默认主题与内置中英文文案。
- **导出与分享**：导出单文件 HTML / PDF / Word（DOCX）/ EPUB 电子书；标题栏一级菜单「复制排版」可把全文排版成通用 / 微信公众号 / 知乎 / 今日头条富文本复制到剪贴板。
- **Windows 集成**：右键菜单与文件关联登记、内嵌应用图标、单文件便携可执行文件。

### Android 端

- 触摸优先界面：顶栏文档操作、底部工具条与弹层菜单，窄屏侧栏改为覆盖层。
- 软键盘友好：键盘上方横向快捷符号栏、点按工具条不收输入法、输入法组合串实时查找。
- 文件保存走系统文档选择器（SAF），二次保存写回原文件；配置与缓存使用应用私有目录。
- 支持导出 HTML / PDF / DOCX / EPUB（含中文 PDF）、顶栏「复制排版」直达按钮、阅读模式、最近文档恢复、新建文档与应用内检查更新。

### Web 端

- 浏览器原生 DOM 所见即所得编辑器（不依赖 `rgpui` canvas），支持块级 Markdown 双向映射。
- 多文档 tab、浏览器本地草稿、源码 / 预览分栏与同步滚动、标题大纲跳转。
- 四套内置主题（浅色 / 深色 / 米黄护眼 / 午夜蓝）通过工具栏「主题」弹出菜单选择，当前项带勾选标记，选择保存在浏览器本地。
- 工具栏「外观」面板可调整编辑区宽度、正文行距与正文字号，拖动即时生效并保存在浏览器本地。
- 工具栏「导出」菜单可下载 Markdown、内嵌样式的独立 HTML 与 EPUB 电子书，或通过浏览器打印另存为 PDF（打印时只保留正文）；「页面设置」可配置纸张、方向与页边距，更多菜单提供「纸张视图」按打印版式排页。
- 专注模式 / 打字机模式 / 快速打开：工具栏按钮或 `Ctrl+Shift+F` / `Ctrl+Shift+Y` / `Ctrl+P`，状态保存在浏览器本地；状态栏显示行数、字符数与字数。
- 查找替换、表格插入与增删行列、本地图片以 `data:` URI 内嵌。
- Front Matter：文档开头的 YAML Front Matter 以独立元数据块显示并原样保留，正文编辑与保存不影响元数据。
- 导入 HTML / Word：打开或拖入 `.html` / `.htm` / `.docx` 文件时自动转换为 Markdown 并新建文档，HTML 脚本、样式与文档头会被忽略，Word 内嵌图片会转成 base64 内嵌图片。
- Mermaid 图表：复用团队自有的纯 Rust `mermaid-renderer`，作为独立 wasm chunk 按需加载；预览与可折叠源码分离，源码仍是 Markdown 唯一数据源。
- 首屏加载画面：wasm 下载 / 编译期间显示明确的加载进度与慢网提示，避免手机弱网下误以为白屏或崩溃。
- 移动端适配：安全区避让、软键盘避让、触摸目标放大、大纲抽屉；窄屏工具栏保持单行横向滚动，不挤压正文。

### TUI 端

- 默认 TUI 构建不含桌面栈，但编入 KGP / iTerm2 / Sixel 图形协议，启动期主动探测终端能力：支持 Sixel 的 Windows Terminal 等自动启用 Sixel Hybrid（正文真字符编辑、仅图片区域真实位图），不支持时回退 Text 真字符 + `▀` 半块图片；保留 PDF / DOCX / EPUB / HTML 导出及 `--export` 命令行导出。`cargo tui-graphics` 额外提供 Mermaid SVG 栅格化，`cargo tui-full` 同时提供完整语法高亮，三者导出能力一致。
- **整体效果仍是实验性**：终端字符网格下块布局、表格、数学公式、主题与对话框的显示和交互弱于桌面 / Web 版，目前只适合轻量查看与纯文本编辑，不建议作为主力编辑环境。
- **单窗口与路径输入**：终端下只有一个原生窗口，多文档以标签页呈现；新建窗口/新建文档不会静默清空当前文档（有未保存内容会先确认）。没有原生文件对话框，打开文件/文件夹、保存、另存为、导出等改为应用内路径输入浮层（Enter 确认、Esc 取消，支持相对路径、引号与 `~` 展开）。
- 已补齐的基础可用项：标题栏与标签条按字符格对齐、正文顶部留白、标签 `×` 可点击关闭、打开/保存/另存为与路径校验可用；其余高级排版与富媒体仍以桌面 / Web 为准。

## 工作区与默认打开方式

桌面端点击底部状态栏「工作区」或按 `Ctrl+W`，展开左侧文件树；点击状态栏「大纲」打开右侧独立大纲面板，两块面板可同时显示，再次点击各自收起。标题栏不再单独放置工作区菜单。

Windows：打开「文件 → 偏好设置 → 文件」，两个按钮都只写当前用户、无需管理员权限：

- 「添加到右键菜单」：在资源管理器中右键 `.md` / `.markdown` 文件，选择「用 Rumark 打开」。
- 「在 Windows 中设置…」：登记打开能力后打开系统设置，由你在其中把 `.md` / `.markdown` 关联到 Rumark；程序不会自动抢占默认应用。
- 移动 EXE 后需要重新点击对应按钮登记。

Windows 构建会内嵌多尺寸应用图标，无需在 EXE 旁额外放置图标文件；已固定的任务栏快捷方式若显示旧图标，可取消固定后重新固定。

## 导出与分享

桌面端在「文件 → 导出」子菜单中导出文件；Android 端在应用菜单里提供同等入口，Web 端在工具栏「导出」菜单中提供下载与打印：

- **导出 → HTML**：生成单文件 HTML（内嵌样式、可选目录，本地图片以 `data:` URI 内嵌、远程图片保留原地址），经另存框落盘；Web 端直接下载。
- **导出 → PDF / Word（DOCX）**：纯 Rust 渲染后另存；PDF 缺中文字体时会弹窗提示。Web 端通过浏览器打印另存为 PDF（打印时只保留正文）。
- **导出 → EPUB 电子书**：按一级标题切分章节并生成阅读器目录，本地图片打包进书内并改写引用，远程图片保留原地址；Web 端亦可下载 EPUB。

**复制排版**（标题栏一级菜单，Android 顶栏有直达按钮，Web 端在工具栏「复制」菜单）把全文排版成带**内联样式**的 HTML 片段写入剪贴板（同时提供 Markdown 纯文本降级），粘贴到平台编辑器无需再调整样式。四个目标：

- **通用**：掘金 / CSDN / 博客后台等兼容标准内联样式的编辑器。
- **微信公众号**：代码块换行转 `<br>`、空格转 `&nbsp;`，列表项包 `<section>`、嵌套列表扁平化（避免微信多画项目符号），强制黑字防暗色模式。
- **知乎**：公式转成知乎专有的 `data-eeimg` 图片（alt 保留源码）。
- **今日头条**：公式转成 SVG 图片（桌面端渲染，Web 端回退源码），避免头条编辑器不识别 LaTeX 公式；Android 手机版不支持富文本粘贴，会提示改用网页版或复制纯文本 Markdown。

核心是 `src/export/rich_text.rs` 的纯 Rust 排版管线，桌面与 Web 共用；样式在渲染时写到每个标签上，不生成 `<style>` 样式表或 class，因为公众号 / 知乎编辑器会剥掉它们。

导出产物里的原始 HTML 会经过安全清洗：脚本标签、事件属性（`on*`）与 `javascript:` 一类危险协议会被剔除或转义为文本。

**图片与图床**：HTML 导出与复制排版时，本地图片以 `data:` URI 内嵌、远程图片保留原地址；EPUB 导出会把本地图片打包进书内。微信公众号等平台可能不接受 `data:` 内嵌图，可先把图片上传到图床换成 `https://` URL：桌面端图片右键菜单「上传到图床」，端点 / 字段名 / `Authorization` 在「偏好设置 → 图片」或 `config.toml` 的 `[image_upload]` 段配置。内置的是通用 HTTP 上传（PicGo 等自建服务可直接用），公众号的 `material/add_material` 需要走自定义端点。未配置图床时，导出与复制排版仍可正常使用（本地图片以 `data:` URI 内嵌）。

**命令行导出**（无界面，适合脚本 / 批量转换）：

```sh
rumark --export pdf notes.md            # 生成 notes.pdf
rumark -e docx notes.md -o out.docx     # 指定输出路径

# 书籍导出：目录下有 book.toml（mdbook 风格）时整本导出
rumark --export epub my-book --book -o my-book.epub
```

书籍模式读取 `book.toml` 的 `[book] title` 与 `src/SUMMARY.md` 的章节顺序；没有 SUMMARY 时按文件名收集 `src` 下全部 Markdown。

## 外部控制（可选）

编译 `automation` feature 后，启动时加 `--control-channel` 会开启本机控制通道（TCP JSON-RPC，带密钥校验）：

```sh
cargo run -p rumark --features automation -- --control-channel
```

监听地址与密钥会写入应用配置目录的 `control-channel.json`，外部脚本或 AI 客户端可据此连接，并调用已注册的命令（如 `rumark::SaveDocument`、`rumark::ToggleWorkspace`、`rumark::ShowVersionHistory`）。默认构建不包含该功能。

## 为什么没有内置 AI 助手

Markdown 就是纯文本，外部 AI 工具（WorkBuddy、Codex、OpenCode 等）可以直接读写文件，不需要编辑器内再嵌一层 AI 助手。Rumark 因此不内置 AI 功能，保持轻量；需要 AI 时用它擅长的外部工具配合即可。

## 校验

```sh
cargo fmt --check
cargo clippy -p rumark --all-targets
cargo test -p rumark
```

- 最小编译验证：`cargo check -p rumark --no-default-features`。
- Web：`cargo clippy -p rumark --target wasm32-unknown-unknown --no-default-features --bin rumark -- -D warnings`、`cargo clippy -p rumark --target wasm32-unknown-unknown --no-default-features --features web-mermaid --bin mermaid_wasm -- -D warnings` 与 `trunk build --no-default-features`。
- 单测聚焦：`cargo test -p rumark <模块路径::测试名>`。
- 本仓是单 crate；根 `Cargo.toml` 中的显式 `[workspace]` 仅用于固定 `resolver = "3"`，没有 workspace 成员。Mermaid 渲染库已拆分为独立仓 [launcher-rs/mermaid-renderer](https://github.com/launcher-rs/mermaid-renderer)，以 crates.io 版本依赖引入，其回归测试在该仓用 `cargo test` 单独运行。

## 参考

- [`docs/ROADMAP.md`](./docs/ROADMAP.md)：功能路线图（现状对照与后续优先级）。
- [`docs/TODO.md`](./docs/TODO.md)：开发进度与验收交接单。
- [`docs/tui-vim.md`](./docs/tui-vim.md)：TUI Vim 模式使用说明（模态按键、命令行与纯键盘保存/退出）。

块式编辑交互与界面设计参考了：

- [Typora](https://typora.io/)
- [velotype](https://github.com/manyougz/velotype)

## 许可

Apache-2.0，见 [`LICENSE-APACHE`](./LICENSE-APACHE)。
