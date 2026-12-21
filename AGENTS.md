# AGENTS.md — rumark（拾墨）

> **致人类贡献者**:本文档是面向 AI 编码助手的项目约定速查表,内容涵盖构建命令、架构约束、内部标识等。人类贡献者请先阅读 [CONTRIBUTING.md](CONTRIBUTING.md),再按需查阅本文档获取细节。文中"不要改回 path 依赖""不要在本仓 patch 框架代码"等表述是对 AI 助手的约束(防止其绕过框架版本管理),人类贡献者按实际场景判断即可。

二进制 crate：基于 `rgpui` 的块式 Markdown 编辑器。

## 构建 / 运行 / 验证

- 构建：`cargo build -p rumark`；运行：`cargo run -p rumark -- [FILES...]`（无参数打开空文档）
- TUI：`cargo tui` 构建、`cargo tui-run -- [FILES...]` 运行，别名固定 `--bin rumark --no-default-features --features tui --target-dir target/tui`：关掉 rumark 的 GUI/导出/高亮默认 feature，且只启用 `rgpui-platform/tui-text`（纯文本，不拉 KGP/iTerm2/Sixel 图形协议，也不拉桌面栈）。因为 `rgpui`/`rgpui-platform` 都是 `default-features = false`，`rgpui` 的 `svg` feature 也不启用，纯 TUI 不再链接 resvg/usvg/tiny-skia 光栅化栈（`rgpui-extra` 的 `rgpui` 依赖已设 `default-features = false`，不会把它拉回来）；Text 模式本就不需要 SVG。此外纯 TUI 也不启用 `mermaid-render` feature（`mermaid-renderer` 及 2.6 MB 排版栈被裁掉，Mermaid 围栏退化为源码文本显示——Text 模式本就不显示图片）；GUI/导出由 feature 自动蕴含它。此外 `rgpui/inspector`（F12 调试面板）改为只由 `gui` feature 启用，纯 TUI 不编入检查器代码。小体积构建用 `cargo tui --profile size`；需要终端像素图形协议但不要 GUI/导出/高亮时用 `cargo tui-graphics`（产物 `target/tui-graphics`）；需要在 TUI 下保留 PDF/DOCX 导出或完整语法高亮时用 `cargo tui-full`（产物 `target/tui-full`，同时保留图形协议）。等价 CLI：`rgpui tui build/run --bin rumark --no-default-features --features tui`（纯文本）或把 `--features` 换成 `tui-full`（完整图形）；`rgpui tui run` 不能把文件参数透传给 rumark，带文件启动请用 `cargo tui-run -- [FILES...]` 或直接在终端运行 `target/tui/{debug,release,size}/rumark.exe [FILES...]`。启用 `tui` feature 后入口在编译期走 `rgpui_platform::tui_application()`（不读 `RGPUI_BACKEND`），release/size 也保持 console 子系统。产物隔离在 `target/tui*`，不要对默认 target 目录跑 `cargo build --features tui`，否则会覆盖 GUI 的 `target/{debug,release}/rumark.exe`；Cargo 无法按 feature 自动切 target-dir，所以靠别名/CLI 固定。
- GUI 构建仍走默认 feature（含 `gui`）：`rgpui-platform/desktop` + `rgpui` 的 font-kit/wayland/x11/windows-manifest/svg/svg-raster-images 由 `gui` feature 显式开启，`rgpui`/`rgpui-platform` 本身声明为 `default-features = false`（`svg` 是核心的可选 feature，默认由 `gui` 转发启用，SVG 图标/导出不受影响）；`rgpui/inspector` 也由 `gui` 转发，F12 检查器仅 GUI 可用。
- 发布构建用默认 `release`（thin LTO）；打安装包用 `cargo build -p rumark --profile size`（体积最小，构建慢）
- 常用参数：`--help/-h`、`--version/-v`、`--detach/-d`（仅 macOS 生效，其他平台忽略）
- 测试：`cargo test -p rumark`（单元测试全在源码内 `#[cfg(test)]` 模块，无独立 `tests/` 目录）
- 单测聚焦：`cargo test -p rumark <模块路径::测试名>`，如 `cargo test -p rumark editor::document`
- 校验顺序：`cargo fmt --check` → `cargo clippy -p rumark --all-targets` → `cargo test -p rumark`
- 推送前必须先执行 `cargo fmt --check` 和 `cargo clippy -p rumark --all-targets`；有格式错误、编译错误或 Clippy 警告时先修复，再推送。
- 手动渲染回归：用 `docs/render-sample.md` 打开验证（覆盖 CommonMark + GFM 扩展、嵌套、边界用例）
- Web 构建：日常开发在仓库根 `trunk build --no-default-features`（dev profile，快）；发布 `trunk build --release --cargo-profile size --no-default-features`（fat LTO + wasm-opt -Oz，约 20 分钟，产物最小）。也可用统一 CLI：`rgpui web doctor` / `rgpui web build --release --profile size`，参数会映射到 trunk。`index.html` 的 `<link data-trunk>` 必须保留 `data-wasm-opt="z" data-wasm-opt-params="--all-features"`：trunk 0.22 自带的 wasm-opt 调用默认不带 feature flags，而 Rust std 的 `memory.copy` 需要 `--all-features` 才能通过校验，缺了会构建失败。不要把它改回 `data-wasm-opt="0"`（体积翻倍）或删掉 params（构建失败）。
- CI 在 `.github/workflows/ci.yml`：`lint`（fmt + clippy `-D warnings`）、`tui`（`cargo tui`）、`android`（`cargo ndk -t arm64-v8a check --lib`，NDK 28.2）三个检查 job；`deploy` job 只 `needs: [lint]`（不依赖 tui/android，避免其 SDK / 终端环境问题卡住 Pages 发布）、仅 `main` 的 push 触发（PR 不部署），用 `trunk build --release --cargo-profile size --no-default-features --public-url "https://launcher-rs.github.io/rumark/"` 构建并走 `actions/upload-pages-artifact@v3` + `actions/deploy-pages@v4` 部署到 GitHub Pages。android job 需先 `actions/setup-java@v4`（temurin 17）再 `setup-android@v3` 且传 `packages: platform-tools`（默认的 `tools` 包已废弃会失败）。Pages 是 `<repo>` 子路径站点，构建**必须带完整 `--public-url`**，否则生成的 `/rumark-xxx.js` 从域名根取会 404；本地默认构建不要带该参数（会污染 dist 的资源路径）。deploy 用 job 级 `pages: write` / `id-token: write` 权限，与 workflow 级 `contents: read` 隔离；首次在仓库 Settings → Pages → Source 选「GitHub Actions」。改 owner/仓库名时同步 public-url 与 README 的 Pages 地址。
- Web 移动端适配全在 `index.html`（纯 CSS + 一段无依赖 JS，**不碰 Rust/wasm**）：`viewport-fit=cover` + `env(safe-area-inset-*)` 避让刘海/手势条；`:root` 的 `--toolbar-h`/`--status-h` 由脚本测量 toolbar/statusbar 实际高度写入，`.workspace` 的 top/bottom 用 `calc(安全区 + 该变量)` 联动，窄屏工具栏换行才不会与正文重叠（媒体查询里的 `140px` 只是脚本运行前的兜底）。窄屏（`max-width:900px`）工具栏按钮触摸目标 ≥44px、正文与所有输入框 ≥16px（iOS 聚焦字号 <16px 会自动放大页面）、大纲改抽屉覆盖并由脚本默认收起。软键盘用 `visualViewport` 计算 `--kbh`/`--vvh`/`--vvtop`，`body.kb-open` 时正文区避让、弹窗贴可视视口顶部且限高可滚动。改这块只需 `rgpui web build` 验证产物，不需要跑 Rust 测试。**坑位**：`.toolbar` / `.statusbar` 必须 `box-sizing: border-box`，且 measure 写 `--toolbar-h`/`--status-h` 前要判等再写（`setVar`）——否则 `height: var(--status-h)` + `border-top: 1px` 在 content-box 下实际高度 = 变量 + 1px，ResizeObserver 读实际高度写回变量会每轮 +1px 自激循环，statusbar 无限变高覆盖全屏（线上 Pages 已实际出现过）。验证可用本地静态服务 + Chrome headless CDP 采样 `--status-h` 是否稳定。
- Web 版是**独立的纯 DOM 编辑器**（`src/web/mod.rs`，wasm 入口 `web_editor::run()`），不走 rgpui canvas 框架：Android 端那套 `mobile.rs` / 软键盘 / `keep_soft_keyboard` / SAF 代码一行都不能复用，也不必复用——浏览器原生已经处理输入法、选区、滚动与长按菜单。移动端适配别往 rgpui 框架或 wasm 里塞。
- `[lib].name = "rumark_lib"` 不能改回与 bin 同名的 `rumark`：trunk 按 target.name 选 wasm artifact，同名会报 `found more than one target artifact`。改名时须同步 `AndroidManifest.xml` 的 `android.app.lib_name` 与 `RgpuiInputActivity.java` 的 `System.loadLibrary`；CLI 的 Android 构建按 `[lib].name` 定位 `librumark_lib.so`。
- 待办与进度交接：`docs/TODO.md`（未提交状态、待决事项、待办任务、验证基线、已知陷阱）

## 依赖与 Feature 约定

- 本仓是单 crate（包名 `rumark`，源码在根 `src/`）：桌面端走 rgpui 块编辑器，wasm 下走 `src/web` 的浏览器原生 DOM 编辑器，两端共用文档模型与 i18n。根 `Cargo.toml` 里保留一个显式 `[workspace]` 仅为固定 `resolver = "3"`，`[profile.*]` 定义在这里。原先独立的 `rumark-core`（i18n + 文本工具）已并入本 crate 为 `src/i18n`、`src/text_offsets.rs`、`src/app_identity.rs`，不要再建回子 crate。`cargo fmt --check` / `cargo clippy -p rumark --all-targets` / `cargo test -p rumark` 覆盖桌面端目标；Web 用 `cargo clippy -p rumark --target wasm32-unknown-unknown --no-default-features` 与 `trunk build --no-default-features` 验证。注意 `src/i18n/mod.rs` 是无条件编译模块（Web 端要取词条），其桌面专属扩展在 `src/i18n/desktop.rs` 用 `cfg(not(wasm))` 门控；`anyhow` 与 `rgpui`（wasm 下 `default-features=false`）必须在 wasm 目标可用。
- `rgpui` / `rgpui-platform` 使用 crates.io 正式版（当前 `1.9.0`，2026-12-20 发布），桌面、wasm、Android 与 `dev-dependencies` 的 `test-support` 项都要版本一致，`Cargo.lock` 锁定精确版本。1.9.0 已包含此前 feat/1.9.0 分支上的平台修复（`keep_soft_keyboard`、`SavePath::target/display_name`、Android 触摸与 IME 修复等），不再需要 git 分支依赖，也不要恢复 `[patch.crates-io]`：`rgpui-extra` 对 rgpui 要求 `>=1.8.3,<2`，会直接复用同一发布版；若临时切回 git 版，必须五处依赖同 URL 并恢复 patch，否则会出现双版本类型冲突。不要改回 path 依赖，不要在本仓 patch 框架代码。
- `mermaid-renderer` 为 crates.io 版本依赖（当前 `0.1`），由独立仓 [launcher-rs/mermaid-renderer](https://github.com/launcher-rs/mermaid-renderer)（MIT）维护。改布局代码请在该仓提交、发包并升级版本号；本地联调临时用 `[patch.crates-io]` 指向旁边 checkout，不要长期改回 git 依赖。该 crate 的测试套件（10 个 suite）是布局回归防线，更新依赖前先确认其全绿。
- 代码高亮是可选裁剪的：`code-highlight-core/official/config`、`html-native` 控制 `tree-sitter*` 依赖。默认全开。各 `build_*_config` 的 `#[cfg]` 必须与注册表里的调用点门控一致（yaml 归 `official`、toml 归 `config`），否则最小构建会引用未链接的 crate。
  - 最小编译验证：`cargo check -p rumark --no-default-features`（未选 `gui`/`tui` 后端时 `src/main.rs` 只编译提示入口，不调用按 feature 门控的 `rgpui_platform::application()`）
  - tree-sitter 版本全部 pin 死（`=x.y.z`），升级需整组对齐，不要单独 bump。
- 构建档位：`[profile.dev]` 本 crate `opt-level = 1`，`[profile.dev.package."*"]` 依赖 `opt-level = 2`，`rgpui`/`rgpui-macros` 再提到 `3`。debug 慢先怀疑自家代码，不要随手调低这些档位（`opt-level = 0` 下块布局与逐帧重绘会慢一个数量级）。
- 现存重型依赖：`printpdf` / `docx-rs`（PDF、DOCX 导出）、`mermaid-renderer`（Mermaid，git 依赖）、`ratex-*`（LaTeX）、`reqwest`（远程图片与网络请求）。加新重型依赖前先确认必要性。

## 结构与入口

- 入口 `src/main.rs`：解析 CLI → `config::load_or_create_app_preferences` → 初始化 `I18nManager` / `theme::init`（rgpui 明暗主题）/ `EditorSettings` / `net::install_http_client` → `components::init_with_keybindings` + `init_app_menu`。改启动流程只动这里。启动恢复与命令行 / 最近文件打开统一走 `app_menu::open_editor_window_loading` → `Editor::load_document_from_path_async`：先出窗显示加载态，后台 `read_markdown_file` 完成后再载入（大文档达到 `editor::DEFERRED_LOAD_THRESHOLD` 走分批载入，失败保留空文档并弹窗）；`app.run(...)` 返回后调用 `config::flush_recent_files()` 把仍在防抖窗口内的最近文件记录落盘。
- 最近文件历史由 `config` 内的进程级 `RecentHistoryStore` 维护：内存即时更新、后台线程按 250ms 防抖合并写盘，`remove` / `clear` 立即落盘，退出前 `flush_recent_files` 兜底；测试用 `*_with_dirs` 辅助函数直接操作指定目录。
- 耗时操作一律放 `cx.background_executor()` 后台执行、回主线程更新 UI：保存写盘、HTML / PDF / DOCX 导出与复制 HTML、粘贴 / 拖入图片的编码与落盘、图片右键内嵌 base64 / 还原文件。保存与导出期间用 `BusyOperation`（`Editor::begin_busy` / `end_busy`）在右上角显示进度提示；保存写盘期间可能继续编辑，完成后用写入文本与当前文本比对决定是否保留脏标记，不要退回 UI 线程同步写盘（同步 `save_to_existing_path` 仅 `#[cfg(test)]` 供性能基线用）。
- `src/editor/`：文档模型与交互核心（`document.rs` 块模型、`tree.rs` 运行时树与可见快照、`derive.rs` 派生数据缓存、`events.rs` 事件分发、`history.rs` 撤销重做、`persistence.rs` 存取与导出、`workspace.rs`、`table_edit.rs`、`render.rs` 渲染、`source_map.rs` 源码映射、`selection.rs`、`find.rs` 查找替换、`context_menu.rs`、`image_menu.rs`、`image_cache.rs` 有界图片缓存、`file_drop.rs`、`status_bar.rs`、`window_layout.rs`、`titlebar_menu.rs` 标题栏菜单展开状态、`close.rs` 关闭保护、`editor_context.rs`）。
- `src/components/{block,markdown,latex,mermaid}/`：各类块渲染；`actions.rs` 是动作定义与按键绑定装配层（`actions!` 宏 + `install_keybindings`），偏好项开关用 rgpui `Switch` 组件（`config/preferences.rs`）。
- `src/{config,i18n,theme,net,export,app_menu.rs,app_identity.rs,file_url.rs,atomic_file.rs,text_offsets.rs,windows_integration.rs}`：设置持久化、多语言、主题、HTTP 客户端、导出渲染、菜单、原子写盘、文本偏移换算、Windows 打开方式与右键菜单登记。`file_url.rs` 仅 macOS（含 test 下）编译，`windows_integration.rs` 仅 Windows 编译；后者只写 HKCU，不碰 `UserChoice`。
- 编辑器根元素挂 `Entity<BoundedImageCache>`（`src/editor/image_cache.rs`）：整棵元素树内的 `img` 共用本窗口的 LRU 缓存（256 条上限、失败 5s 后自动重试）。新增图片渲染路径不要在根元素之外另建缓存，也不要退回框架全局 `fetch_asset`（它会把 `Err` 永久缓存）。
- 所有落盘统一走 `atomic_file`（`write_text`/`write_bytes`/`copy_file`：同目录临时文件 → `sync_all` → 重命名，失败清理临时文件），不要再用裸 `std::fs::write`/`fs::copy` 写配置文件、文档、粘贴图片或缓存。临时名带进程号与 UUID（同进程并发写同一目标不互撞），重命名遇共享冲突只短时重试 3 次。
- 文档读取一律走 `editor::read_markdown_file`（剥 UTF-8 BOM，非 UTF-8 返回 `NonUtf8Document`），提示文案用 `editor::read_error_detail`；不要再用 `std::fs::read_to_string` 直接读 Markdown，也不要在读取失败时只 `eprintln!`（release 的 Windows 没有控制台）。
- 界面文案走 rgpui 通用 `I18nManager` 包装（`src/i18n/mod.rs`，键值包 `zh-CN.json`/`en-US.json` 内嵌；热路径传 owned `I18nSnapshot`，勿持 `cx.global` 借用跨 `&mut` 调用）。键名一律下划线分层 `域[_组]_项`（如 `menu_file_save`、`keys_save`、`table_column_align_left`），域固定为 `win`/`dialog`/`menu`/`message`/`pref`/`keys`/`find`/`workspace`/`context`/`insert`/`table`/`image`/`code`/`status`/`export`；新增文案沿用该规范，两包键集必须一致。
- 颜色直接用 rgpui `Theme` 调色板（`theme.colors.X` 经 `Deref` 可写作 `theme.X`）；布局/字排是 `theme` 模块的 `ThemeDimensions::DEFAULT` / `ThemeTypography::DEFAULT` 常量。默认主题为明暗两档（id 为 `rumark`(暗)/`rumark-light`(亮)）；桌面依赖在 `Cargo.toml` 启用 `rgpui/bundled-themes`，框架内置的 37 套主题（Catppuccin / Gruvbox / Tokyo Night 等）由 `ThemeRegistry` 自动注册，`theme::available_theme_catalog` 会把它们连同默认主题与用户导入主题一起列出，`set_theme_by_id` 对非内置 id 走 `Theme::apply_named` 按名称切换——主题菜单与偏好设置下拉无需逐个内置即可显示全部。另有用户主题包导入（`AddThemeConfig` 动作 → `theme::load_theme_config`）。测试断言目录数量时不要写死（会随上游主题数变化），只校验关键主题存在。
- Web 端主题与桌面端是两套独立实现：`src/web/mod.rs` 的 `WebApp::WEB_THEMES`（`light`/`dark`/`sepia`/`nord`，按钮循环切换、标识存 localStorage）对应 `index.html` 的 `body[data-theme]` CSS 变量块，配套 i18n key 为 `web_theme_*`（四个 json 文件都要同步）。改 Web 配色只动 `index.html`，不要往 rgpui/wasm 里塞。
- 窗口标题栏：桌面端直接用 rgpui `TitleBar` 组件（`app_menu.rs` 的 `rumark_window_options` 只做选项基座；编辑器渲染单行 `TitleBar`：开头品牌名 + 框架 `Button` 菜单（`dropdown_menu` 下拉，定位/子菜单由组件处理），右侧三键由组件自动追加；有菜单时清零组件左内边距）：高度固定 34px（`TITLE_BAR_HEIGHT`），流式布局占位；窗口关闭一律走平台路径，经窗口级关闭保护拦截。Android 端不注入 `TitleBar` 选项，改由 `src/editor/mobile.rs` 渲染移动端顶栏（`AppBar`：文档标题 + 撤销/重做/保存）、底部工具条（菜单入口 + 格式/插入/段落/查找/视图）与 `BottomSheet` 弹层；菜单项从 `app_menu::MobileMenus` 扁平化（平台层在 Android 上 `get_menus()` 恒为 `None`，`install_menus` 把 `Menu::owned()` 存入全局），窄屏侧栏改覆盖层。
- Android 移动端输入链：`Block::replace_text_in_range` 把 IME 提交的 `"\n"` 转发 `on_newline`、把块首退格哨兵 `\u{0008}` 转发 `on_delete_back`（`newline_dispatch_active` 防重入）。块首退格依赖 `android/app/src/main/java/launcher/rgpui/RgpuiInputConnection.java`：原生 `deleteSurroundingText` 在偏移 0 算出的删除范围为空、框架不会回调输入处理器，Java 桥在选区 0..0 且非组合态（快照未组合时 `marked` 推 0..0 而非 -1，按区间为空判断）时改发哨兵字符。输入法 `sendKeyEvent` 只处理 `ACTION_DOWN`（Gboard 退格/回车成对发 DOWN/UP，否则一次退格删两字、回车插两个换行）；IME 操作后框架在帧渲染完补推一次快照，焦点切到新块后 Java 选区才与 native 一致；触摸拖动滚动按事件位置命中并记录上次触摸位置算增量。这些框架修复已进 rgpui 1.9.0 发布版（原 feat/1.9.0 分支 `cbd641f1`、`3382d62b`、`68e93a58`）。`RgpuiInputConnection.java` 属于框架胶水，`rgpui android sync` 会用上游模板覆盖（模板已同步块首退格修复），同步前保留这段改动。
- Android 移动端菜单：底部工具条、顶栏撤销/重做/保存、软键盘快捷栏上的按钮都要挂 `.keep_soft_keyboard()`（rgpui 1.9.0 发布版提供，原 feat/1.9.0 分支 `ae8037ff`），否则触摸会把焦点从正文抢走、系统收起输入法，表现为「点插入没反应」。软键盘展开时点分类按钮只在工具条上方切换横向图标快捷栏（`mobile_quick_bar`，默认格式），不弹 `BottomSheet`；键盘收起时仍走底部弹层。判断键盘可见不能只看 `rgpui_android::keyboard_height()`：连续切焦点时 hide/show 会把该值归零而 IME 仍在，需用「`window.bounds()` 全高 - `viewport_size()` 高 > 100px」兜底；快捷栏外层用 `overflow_x_scrollbar()` 时必须给显式高度，否则包装器的 `size_full()` 会把底部工具条挤出视口。快捷栏只用符号/图标，文案放 `aria_label` / `tooltip`，点击闭包不设置 `mobile_sheet = None`、不收键盘。
- Android 保存链路：`SavePath::target()`（rgpui `ae8037ff`）带回 SAF URI，`write_to_save_path` 返回 `SavedTarget { path, uri }`；`android_paths::remember_saved_copy` 把副本放在 `files/saved/<uuid>/` 并写 `<uuid>.uri` 侧车。载入副本时 `replace_document_from_root_blocks` 恢复 `document_uri`，之后 `save_document` 走 `save_to_android_uri_async` 直接写回原 URI（同时刷新私有副本），不再反复弹 SAF 另存。`save_prompt_pending` 仅用于另存对话框挂起去重，取消/错误/成功都要复位并成对 `end_busy`。`src/lib.rs` Android 入口优先 `first_existing_recent_markdown_file()` + `open_editor_window_loading` 恢复上次文档，保存成功立即 `flush_recent_files()`，进程退出再兜底一次；Android 载入后不自动聚焦首块，避免启动弹键盘。
- 滚动条几何：缩略条高度用 `28.0_f32.min(track_height)` 作 clamp 下界。软键盘显隐过渡中视口可能只有 1px，`track_height = viewport_height.max(20.0)` 会小于 28，直接用 `clamp(28.0, track_height)` 会 panic 并杀掉 Android 进程。

- Android 单窗口语义下平台 `active_window()` 恒为 `None`：任何经 `with_active_editor` 分发的菜单动作（另存为/导出/关于等）都必须通过 `fallback_editor_window(cx)` 回退到 `cx.windows()` 里根视图为 `Editor` 的窗口，否则静默失效。
- SAF 另存的用户自定义文件名必须由 `SavePath::display_name()`（rgpui `60daf787`）回传并用于私有副本命名；只靠 `path()` 的建议名会让标题一直显示 `untitled.md`。Java 侧 `RgpuiPathPicker.displayName` 用 `OpenableColumns.DISPLAY_NAME` 查询，失败时从 URI 末段解码兜底。
- 任何 `focus_block` 创建新块后都要紧接着调 `request_active_block_scroll_into_view(cx)`：只置 `pending_scroll_active_block_into_view` 不置 `pending_scroll_recheck_after_layout`，新块尚无 `last_bounds` 时一次性滚动会用旧块边界，光标落在视口外不跟随。
- Android 构建产物统一在仓库根 `target/android/`：Gradle 构建目录（APK 在 `target/android/app/outputs/apk/{debug,release}/app-*.apk`）、项目级 Gradle 缓存 `target/android/.gradle`、cargo-ndk 的 `.so` 在 `target/android/jniLibs`。配置分别在 `android/build.gradle.kts` 的 `allprojects { layout.buildDirectory }`、`android/gradle.properties` 的 `org.gradle.projectcachedir` 与 `android/app/build.gradle.kts` 的 `jniLibs.srcDirs("../../target/android/jniLibs")`；不要改回 `android/app/build` 与 `src/main/jniLibs`，`rgpui android build` / `install` 同时识别新旧布局。`android/` 下只保留源码与 Gradle wrapper。
- 块文本测量走 `Window::request_measured_layout_simple`，不要“顺手”迁到 1.7 带 `fingerprint`/`text_state` 的复用入口：`TextLayout` 只有只读访问器（`line_layouts`/`bounds` 等），外部无法写入自己的换行结果，carry 命中时会交还空状态、绘制阶段拿不到行。框架侧开放写入后再评估。
- 内部标识（改名会破坏已存用户配置）：内置主题 id（`rumark` / `rumark-light`，映射到组件明暗两档）、action 命名空间（`rumark::...`，用户键位配置依赖）、测试临时文件 `rumark-*` 前缀（`config` 的历史记录过滤器依赖它）。应用标识与配置/缓存目录为 `rs.launcher.Rumark`。
- 版权：`LICENSE-APACHE` 正文为 Apache-2.0 标准文本（文件头版权为 `launcher-rs`）；不要改 `LICENSE-APACHE` 正文。

## 注释与语言规范

- 代码注释一律用中文（`//`、`///`、`//!` 全部中文；含测试模块内的注释）。
- 用户可见文案走 `i18n`，不要在代码里硬编码中英文混排的新增字符串。
- 文档（`README.md`、`AGENTS.md`）使用中文。
- **解释性内容一律使用中文**：提交信息（`type: 中文描述`）、`CHANGELOG.md` 条目、Release 说明、Issue / PR 回复、生成器与脚本里的用户说明等，都写中文；代码标识符、命令、路径保持原样即可。

## 版本发布与 CHANGELOG 规范

- 用户可见的变化（新功能、修复、行为变更）及时写入根目录 `CHANGELOG.md` 的「未发布」段，条目面向用户描述，不写内部实现细节；提交代码时顺带更新。
- 发布流程：把「未发布」段改名为对应版本号并补日期（版本号须与 `Cargo.toml` 一致）→ 改 `Cargo.toml` 版本号（含 `Cargo.lock` 中自身条目）→ 提交 → 打 `v<版本号>` 标签推送。
- tag `v*` 推送触发 `release.yml`：工作流校验标签与 `Cargo.toml` 版本一致，并自动从 `CHANGELOG.md` 提取对应版本段落（`## [x.y.z]` 到下一个 `##` 之间）作为 Release 说明，末尾追加固定的安装包说明；CHANGELOG 缺该版本段时回退通用文案并打 warning——**发布前务必补齐段落，避免 Release 页看不到更新内容**。
- 手动 workflow_dispatch 触发的是滚动 `latest` 构建，不取 CHANGELOG。

## 平台与测试注意

- 平台分支多用 `#[cfg(target_os = "macos")]`：`--detach` 重启自身、`on_open_urls` + 150ms 延迟启动窗口、`file_url`。非 macOS 改动后仍要在本机跑通测试，macOS 特有逻辑不要在 Windows/Linux 下强行验证。
- `#[cfg_attr(all(not(debug_assertions), not(feature = "tui")), windows_subsystem = "windows")]`：GUI release 下 Windows 无控制台，`eprintln!` 调试信息看不到；TUI 构建（`tui` feature）不设该属性，keep console 子系统以便终端接管输入输出。
- 已知被裁功能：版本更新检查（不要“补回”，也不要加回 `semver`）。HTML 单文件导出、PDF/DOCX 导出仍在，导出产物里的原始 HTML 必须经 `components::markdown::html::sanitize_html_fragment` 清洗，别绕过它直接 `push_html`。Mermaid 导出统一走 `export/mermaid.rs`（HTML 内嵌 SVG data URI，PDF/DOCX 走 resvg 栅格化为 PNG），渲染失败回退等宽源码；新增导出格式时沿用该路径，别再让 Mermaid 退回 `Block::Code`。
- 配置文件 `config.toml` 带 `version` 字段：解析失败时备份为 `config.toml.bak` 并重建默认配置，由 `PendingConfigRecovery` 在首个窗口弹窗告知；版本号高于当前实现时不得回写默认值。
