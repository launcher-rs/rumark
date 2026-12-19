# TODO — 拾墨（rumark）进度交接单

> 用途：把当前进度、待决事项与验收方式落成文件，**下一次照此直接执行**，不必翻聊天记录。
> 约定：完成一项就删掉该条目；修复记录一句话说清状态与结论，细节留在代码注释和 CHANGELOG。
> 已修复并验证的内容简明留档，另保留长期有效的坑位知识；状态只标「已修复 / 待处理」，不记提交进度。

## 1. 修复记录

- **已完成** Web/WASM 移动端轻量适配（纯 `index.html`，未碰 Rust/wasm）：`viewport-fit=cover` + `env(safe-area-inset-*)` 避让刘海/手势条；脚本测量 toolbar/statusbar 真实高度写入 `--toolbar-h`/`--status-h` 联动 `.workspace`，窄屏工具栏换行不与正文重叠；窄屏按钮 ≥44px、正文/输入框 ≥16px 防 iOS 聚焦缩放、大纲默认收起为抽屉；`visualViewport` 算键盘高度，`body.kb-open` 时正文避让、弹窗贴顶限高。验证：`rgpui web build` 成功，`dist/index.html` 含全部改动，`node --check` 内联脚本通过。未做真机视觉回归——环境无浏览器截图工具，需人工在 iOS Safari / Android Chrome 上确认换行与键盘表现。
- **已完成** 多端工具链体检：`[lib].name` 改为 `rumark_lib`（同步 Manifest / Java `loadLibrary`），解决 trunk 的 lib/bin 同名 artifact 冲突；用 `rgpui windows build --release` 验证 Windows 产物、`rgpui web doctor/build --release` 验证 Web/WASM 产物（dist 中 wasm 约 630KB）、`rgpui android build --profile size` 验证 APK 51.9MB 且真机启动正常（`target/shots/r1.png` 显示 `mynote.md` 与正文，无白屏 / JNI 失败）。rgpui-cli 同步新增 `web` 平台、桌面 `--profile`、按真实 `[lib].name` 定位 `.so`，并修复 `rgpui new` 模板的 lib/bin 同名、桌面入口 `App::default()` 失效、缺 Web 脚手架 / `[workspace]` 等问题；生成工程实测 `rgpui web build` 与桌面 `cargo check` 均通过。
- **已完成** 第二轮 Android 真机反馈：①launcher 图标换成 rumark 品牌铅笔（`ic_launcher_foreground.xml` + 背景 `#153C46`）；②回车新建块补 `request_active_block_scroll_into_view`，让布局后重试滚动跟随光标（含回归单测）；③`SavePath::display_name()`（rgpui `60daf787`）回传 SAF 另存框真实文件名，`remember_saved_copy` 据此命名私有副本并刷新标题；④`with_active_editor` 在 Android 回退 `cx.windows()` 中的编辑器根视图，修复菜单另存为/导出/关于点击无响应。验证：fmt、clippy 0 warning、test 1094、最小构建、wasm clippy、ndk lib check、release APK 真机验收。
- **已完成** Android 真机三项反馈修复（工具条交互 / 保存 / 重启恢复）：rgpui feat/1.9.0 `ae8037ff` 新增 `InteractiveElement::keep_soft_keyboard()` 与 `SavePath::with_target()/target()`；rumark 侧修复 `scrollbar_geometry` 在极小视口 `clamp(28.0, 20.0)` 的 panic（含回归单测），底部工具条改为图标按钮并新增键盘展开时位于其上方的横向图标快捷栏（格式/插入/段落/视图分类切换，符号代替文字，点击保持输入焦点与键盘），另存结果带回 SAF URI 并以 `<uuid>.uri` 侧车持久化，二次保存直接写回原 URI 并同步私有副本，`src/lib.rs` 启动优先恢复最近文档且保存成功立即落盘最近文件，另存对话框挂起期间防重复弹框并配对 `end_busy`。真机 `ce091719f04ed022047e` 验收：键盘展开点「插入」不再退出、快捷栏切为插入符号且键盘保持、二次保存不再弹 SAF 且原文件被覆盖、杀进程重启恢复标题与内容且无白屏；已知边界：连续快速点两处正文时框架的 `keyboard_height` 会短暂归零，快捷栏可能暂时隐藏，重新聚焦/键盘高度恢复后重现。验证：fmt、桌面 clippy 0 warning、`cargo test` 1093 通过、`--no-default-features` check、wasm clippy、`cargo ndk check --lib`、release APK 安装与真机截图。
- **已完成** 性能 backlog 收尾：① 保存写盘、HTML / PDF / DOCX 导出渲染与写盘、复制 HTML 全部移到后台执行，期间右上角显示进度提示（「正在保存…」/「正在导出…」），保存中防重复保存，写盘期间再编辑保留脏标记，待保存关闭与拖放替换的竞态照旧处理；② 粘贴图片、拖入图片的编码 / 落盘 / Markdown 生成，以及图片右键「内嵌为 base64」「还原为文件」都在后台完成（`ImagePasteBehavior::None` 的本地图原地引用仍保持早退，不复制不改名）；③ 启动与命令行 / 最近文件打开改为先出窗显示加载态，后台读盘后再载入，失败保留空文档并弹窗说明，大文档继续走分批载入；④ 最近文件历史改为内存即时更新 + 后台线程按 250ms 防抖合并写盘，移除 / 清空立即落盘，退出前 `flush_recent_files` 兜底。附带：Word 12 核对 `render-sample.docx` 样张——标题 1–6 均被识别（字号 20/17/15/13.5/12/11、粗体、OutlineLevel 1–6）、`Code Block`×138、`Quote`×30、7 张表边框启用（单线）且表头底纹 EDEDED、单元格上下 4pt / 左右 6pt 内边距、无目录，全部符合预期。验证：fmt、桌面 clippy、`cargo test -p rumark` 1092 通过、`--no-default-features` check 全绿。
- **已完成** Android 移动端适配（真机验证）：平台基线（安全区、自绘顶栏、系统栏配色、私有目录、SAF 保存提交、启动不弹键盘）之上，新增 `src/editor/mobile.rs`：Android 走 `AppBar` 顶栏（文档标题 + 撤销/重做/保存）、底部工具条（菜单 + 格式/插入/段落/查找/视图）与 `BottomSheet` 弹层（应用菜单从 `cx.get_menus()` 扁平化，行内格式/插入/段落/视图复用既有 `on_*` 处理器），窄屏侧栏改覆盖层；`rumark_window_options` 在 Android 不注入 `TitleBar`。输入链：`Block::replace_text_in_range` 把 IME 提交的 `"\n"` 转发 `on_newline`（`newline_dispatch_active` 防重入），把 Java 桥在块首退格时改发的 `\u{0008}` 哨兵转发 `on_delete_back`（原生 `deleteSurroundingText` 在偏移 0 算出的删除范围为空，框架不会回调输入处理器）；`RgpuiInputConnection` 在选区 0..0 且非组合态时走哨兵。返回键：根容器 `track_focus(&root_focus)`，`DismissTransientUi` 关掉浮层才 `stop_propagation`，否则 `propagate` 交还框架 `back_key_action`。经验：rgpui 8fb0f937 起右键菜单全窗透明层带 `occlude`，菜单打开时点外部第一次只关菜单，`right_click_opens_exactly_one_context_menu` 已按新语义更新。真机联调补修（已推 rgpui feat/1.9.0）：触摸拖动滚动命中与增量（`cbd641f1`）、输入法 `sendKeyEvent` 只处理 ACTION_DOWN（`3382d62b`）、IME 拆块后帧渲染完补推快照（`68e93a58`）；`MobileMenus` 替代 `cx.get_menus()` 供菜单弹层读取；Java 桥块首判定改看 `marked` 区间为空；冷启动在 Android 聚焦 `root_focus` 让返回键动作可达。真机已验证：菜单弹层滚动、Gboard 提交/退格/回车/块首退格删空块、返回键关弹层→收键盘→退出、键盘避让不双重垫高。验证：fmt、桌面 clippy、`cargo test -p rumark` 1086 通过、`--no-default-features` check、wasm clippy、`cargo ndk check --lib` 全绿。
- **已修复** 表格边框悬停抖动（issue #2）：悬停反馈不再改变表格布局，实机确认顶部 / 右侧 / 底部边框悬停稳定。
- **已完成** rgpui 切 git 源码：四处依赖改用上游 `main`，`[patch.crates-io]` 统一 rgpui-extra 的依赖源，完整校验与最小构建通过。
- **已修复** 两个对话框测试失败：测试初始化补上缺失的 `PendingApplicationQuit` global，全量测试通过。
- **已修复** DOCX 导出观感与导出目录：补齐文档级默认字体/字号/行距，并注册具名样式（Heading1-6、Title、CodeBlock、Quote）——WPS/Word 能识别语义而不是当成无样式段落；表格网格线、表头底纹与单元格内边距（上下 4pt、左右 6pt）、代码块与行内代码底纹及内边距、真实横线（只写下边框，避免变成矩形）、公式栅格化为图片、emoji 单独换 Segoe UI Emoji 字体；代码块上下与表格前后各留 6pt 空白；HTML / PDF / DOCX 默认不带目录，旧配置自动迁移为关闭。
- **已处理** 样张开头的 HTML 注释按 Markdown 语义跳过，不进入导出。
- **已修复** 配置版本高于当前构建时保存偏好设置报错：启动加载改为备份原文件并重建默认配置，恢复提示区分「损坏」与「版本不兼容」；偏好窗口保存路径不再报版本错误，单测覆盖备份、重建与保存链路。
- **已修复** Ctrl+F 查找焦点被匹配内容抢走：输入防抖重搜、回车 / Shift+回车切换匹配、前后匹配按钮与替换后重定位统一不设置 `pending_focus`；关闭查找栏时按 `active_entity_id` 把焦点还给匹配块。
- **已修复** 上述不聚焦改动导致匹配不再高亮 / 上一个下一个看似无反应：`focus = false` 时把命中区间同时写入 `editor_selection_range`（块未聚焦也会绘制高亮），切换匹配前先清掉上次的持久高亮；`ensure_focused_caret_visible` 在没有聚焦块时回退到 `active_entity_id` 对应块，滚动定位恢复。单测覆盖输入重搜与回车切换两条路径，并断言高亮字段与滚动请求。
- **已修复** 大纲补齐 Setext 标题识别；右侧大纲面板由状态栏最右侧按钮控制，左侧工作区只保留文件树；本地和内嵌图片加载前按固有比例占位；图片缓存增加解码字节预算，远端失败冷却调整为 30 秒。
- **已修复** 状态栏「大纲」按钮二次点击会关掉大纲并弹出工作区：真因是框架命中框 id 每帧从 0 重排（`Window.next_hitbox_id` 归零，只保证帧内唯一），面板开关改变绘制顺序后同一个 id 落到别的元素上——实测点在大纲面板里的 `(930,102)` / `(930,110)` 分别派发到「大纲」「工作区」条目。状态栏两个按钮现按点击位置兜底校验（只在窗口底部条带内响应）；单测覆盖条带判定与两侧面板独立开关。
- **已改造** 工作区搜索从独立窗口改为侧栏内视图：原窗口没有关闭按钮、点击命中会新开编辑器窗口且不定位，根因是 rumark 目前一窗一文（没有 tab 承载多文档）。现在搜索视图复用文件树同一条打开路径：命中在当前窗口换文档，并记录 `PendingReveal`（查询词 + 行号），文档就绪后按当前源码重算匹配区间选中并滚动到视口；命中恰好是当前文档时只定位、不重读磁盘，避免丢掉未保存修改；命中打开后结果列表保留，接着点下一条即可连续跳转。批量替换一并移除——单文档模型下无法预览跨文件改动，且写入没有撤销。两块面板现在可同屏，宽度按「正文至少 360px」平分剩余空间，避免拖宽侧栏后正文被挤成零宽。
- **决定不做** 「取消工作区搜索」：跨文件找内容仍是实际需求，问题出在载体（独立窗口）而不是搜索本身；改成侧栏内视图后无需 tab 也能用，后续多文档落地可直接复用。
- **已修复** 工作区文件树「点开一个文件后再也点不动」：真因在 rgpui —— `HitboxId` 每帧从 0 递增、只保证帧内唯一，而 `reuse_prepaint` 把上一帧子树原样搬进新帧时既不重新分配、也不推进计数器，新元素于是重新发出复用行占用的旧编号；`hit_test` 只按编号认人，表现为「树看得见、鼠标是文本光标、点击无反应」。框架侧已修（编号改为元素 id 路径哈希 + 同路径出现序号，见 rgpui dev `fix: 命中框编号改由元素 id 路径派生`），全量 967 项单测通过。rumark 侧文件树仍保留自渲染（`flatten_file_tree` + `render_workspace_file_row`）：少一层子视图复用、行为更可控，改动不回退。
- **坑位知识** rgpui 1.8.5 的命中框 id 是帧内编号（绘制顺序一变即错位），任何「点了别处却触发了这里」的怪现象优先怀疑跨帧 id 错配。**1.8.6 起已根治**（含 crates.io 版本）：`HitboxId` 改由元素 id 路径哈希派生，跨帧/跨复用稳定；本仓已升级到 1.8.6，仍在 1.8.5 的分支/环境排查时先确认依赖来源。
- **已修复** 工作区文件搜索体验：输入即搜（200ms 防抖、回车立即搜），大小写 / 全词选项可切换，命中片段高亮、文件与行号分列、长行截取上下文、500 条截断提示；单测覆盖匹配选项、预览定位与截断。
- **已新增** 工作区跨文件搜索（ignore 遍历、50ms/50 条批量刷新）；滚轮缓动与超长文档锚点局部坐标按反馈回退，滚轮恢复即时滚动。
- **已修复** 工作区搜索命中打开失败后残留的定位请求：待定位状态带上目标路径并在消费前校验，打开失败统一清理，不再拿旧查询在别的文档上误定位；单测覆盖目标未就绪时保留请求且不误高亮。
- **已移除** 帮助菜单「消息历史」窗口及其诊断记录、落盘与 i18n 入口：运行错误仍直接弹窗提示，不再写本机 `messages.json`；菜单/动作/单测同步清理，相关 2 项单测随之删除。
- **决定不做** 导出首行缩进：Markdown 正文无首行缩进，导出与预览保持一致。
- **保持现状** 远程图片仍尝试下载并内嵌，失败回退替代文本；样张里 `example.com` 的测试图不可达，显示占位属预期。
- **已完成** `rumark-web` 从 rgpui 文本域 + 预览脚手架改为浏览器原生 DOM 所见即所得编辑器，支持块级 Markdown 双向映射、快捷输入、列表/任务/表格编辑、源码与预览模式、草稿/文件/主题本地化；并补上标题大纲侧栏与多文档 tab（切换/新建/关闭、按文档独立恢复草稿）。
- **已修复** Web 编辑器新建 / 切换 tab 后初始光标落点不正确，以及点击正文空白处时光标停在编辑器根节点的问题。
- **已修复** Web 状态栏未固定底部（内容少浮在页面中部、内容多被挤出屏幕）：真因是 `.app` 的 flex 高度约束在嵌套 flex 中被内容的 `min-height:auto` 层层撑开（视口 424px 而 `.workspace` 算出 835px）。改为 `.app` 用 `position:fixed;inset:0`，工具栏 / 工作区 / 状态栏全部绝对定位钉在视口上（工作区 `top:46px;bottom:26px`），`.doc` 与大纲面板补 `min-height:0` 并在自身区域滚动。用无头浏览器注入探针实测：视口 424px 时状态栏位于 397–424px、`.doc` 内容 800px 在 317px 视窗内滚动；截图确认贴底。经验：预览面板里判断固定定位不要用无头全页截图（会把整页截下来），要读 `getBoundingClientRect()`。
- **已完成** Web 编辑器新增源码/预览分栏模式（左侧源码、右侧实时预览、按比例同步滚动，大纲跳转同时定位两侧）与自定义右键菜单（编辑区/源码区分组显示，支持撤销重做、剪贴板、全选、格式化与源码结构插入，Esc 或点击外部关闭）。浏览器探针实测：分栏时 live 隐藏、source/preview 各占一半；源码输入即时刷新预览；右键菜单分组正确且 Esc 可关闭。
- **已完成** Web 多文件拖拽打开 + 未保存更改保护 + 浏览器草稿库：`DocumentTab` 增加 `baseline` 快照（旧会话自动迁移为已保存）与 `from_file`，输入后即时刷新 tab 圆点；关闭有更改的 tab 弹模态框三选一（存浏览器草稿 / 下载文件 / 放弃），取消与 Esc 保留 tab；`Ctrl+S` 或下载后 `mark_saved` 清圆点。草稿存 `rumark-web-drafts`（同名覆盖），工具栏草稿面板可打开/删除。拖拽监听改为多文件、按扩展名与 MIME 过滤、拖入高亮与状态提示。浏览器探针两轮全过：dirty 标记、关闭弹窗、存草稿/下载/放弃/取消、草稿打开删除、多文件拖入（4 tabs）、非 md 过滤提示。注意桌面 WASM 构建锁常被预览服务的 trunk serve 占用，需等其释放；探针 HTML 要放在 dist 同目录并用自定义 MIME（`.js`→text/javascript、`.wasm`→application/wasm）的本地服务，Chrome headless 用 `--virtual-time-budget` + `--dump-dom` 读取注入结果；下载分支探针会触发浏览器下载导致 dump-dom 卡住，验证时跳过。
- **已完成** Web 插入表格改为弹出行列设置对话框（1–20 行/列，默认 2×2），编辑区右键「表格」与源码区右键「插入表格」共用；确认后按指定尺寸生成，源码区插入到光标处、编辑区插入到当前块后并聚焦首单元格。Esc / 点遮罩 / 取消关闭。新增 i18n 键 `web_table_*`，中英各 412 项键集一致。浏览器探针验证：3×4 插入得到 3 行 4 列表头「列 1..列 4」，源码区 1×1 插入成功，Esc 与取消关闭正常。
- **已修复** Web 输入 `* ` 触发无序列表后圆点后多出 `[]`（任务勾选框）：`apply_markdown_shortcuts` 的 `bullet|ordered|task|task-done` 分支里，原本只有 `ordered` 走清理勾选框分支，`bullet` 错误落进 `else` 被当成任务列表设置 `data-checked` 并 `ensure_check_mark`。改为只有 `task`/`task-done` 加勾选框，`bullet`/`ordered` 清理 `data-checked` 与 `.md-check`（有序另补 `data-number=1`）。探针用独立页面加载 + localStorage 注入空文档避免输入累积，实测 `* `→bullet 无勾选、`- [ ] `→任务列表有勾选、`1. `→ordered 无勾选、`# `→heading 无勾选。
- **已完成（实验分支 research/unified-platform，未推送）** 桌面与 Web 合并为单个 `rumark` crate：第一版让桌面 rgpui 编辑器直接编译到 wasm（39MB），但 Web 端退化成 canvas 路径、丢掉全部原生所见即所得体验，headless 还因无 WebGPU 在 `open_window().unwrap()` 崩溃。第二版改为按平台分流：`src/main.rs` 用互斥 `cfg` 提供两个 main，桌面保留完整 rgpui 主循环，wasm 直接调用 `src/web/mod.rs` 的 DOM 编辑器（原 `crates/rumark-web` 三个源文件迁入 `src/web/`），并删除旧 crate、从 workspace members 移除。Cargo.toml 把桌面专属依赖（rgpui/rgpui-platform、zip/reqwest/rgpui-extra、ratex、mermaid、sys-locale 等）门控到 `cfg(not(wasm))`，Web 只保留 serde / futures / pulldown-cmark + 浏览器绑定（rumark-core 已并入本 crate）。页面换成原 Web 编辑器完整 HTML（工具栏、大纲、状态栏、快捷键帮助、favicon），去掉不再需要的 COOP/COEP 头。验证六项全绿：fmt、原生 clippy `--all-targets -D warnings`、wasm clippy `-D warnings`、`cargo test -p rumark`（1070 通过/10 忽略）、原生 check、wasm check；`trunk build --no-default-features` 产物从 39MB 降到 1.2MB（后续优化后 release 约 470KB，见下）。CDP 探针确认页面渲染出 `#rumark-app`、11 个块、工具栏与固定状态栏，wasmBindings 已加载。经验：务必用带正确 MIME（`.js`→text/javascript、`.wasm`→application/wasm）的本地服务并禁用 Chrome 缓存，否则模块脚本被 `text/plain` 拒绝，误判为 wasm 未执行。
- **已完成** Web 键盘快捷键体系：对齐桌面端语义但避开浏览器保留键（Ctrl+数字切标签、Ctrl+U 查看源码、Ctrl+T/W/N 等）。行内格式用 Ctrl/Cmd+B/I/K + U/Shift+X/`；块级排版用 Alt+0/1..6（正文/标题）与 Ctrl/Cmd+Shift+7/8/9/Q/E/H（列表/引用/代码块/分隔线）；全局 F1 帮助、Ctrl/Cmd+/ 实时源码切换、Ctrl/Cmd+S 下载、Esc 关浮层。新增 `insert_code_block` 与 `toggle_source_mode`；帮助面板文案走 i18n，新增 `data-i18n-html` 让内置文案可渲染 `<kbd>`（仅用于可信 i18n，非用户输入）。中英各 421 键一致。行内代码最初用 `execCommand("insertHTML", "<code>...")`，实测选中文字会被替换丢失；改为 DOM Range（`delete_contents` + `insert_node` + `set_caret`）后选中文字完整包进 `<code class="md-code">`。CDP 逐键实测全过：F1 帮助开关（52 个 kbd 标签正确渲染）、Ctrl+/ 模式切换、Alt+1/0 标题正文、Ctrl+Shift+8/7/9 三种列表、Ctrl+Shift+E 代码块、Ctrl+B/I/U/Shift+X 格式、Ctrl+` 选中文字包裹行内代码。经验：CDP 同一个 evaluate 块里设置选区后立即 `getRangeAt(0).toString()` 会读到空，选区同步有延迟，要分两次 evaluate。
- **已修复** Web 输入 `* ` 转成圆点后光标停在圆点前面（位置不对）：根因是列表块用 `display:flex`，空文本节点在 flex 容器里不产生行盒，`getClientRects()` 为 0，浏览器把光标算到第一个 flex item（圆点 `::before`）之前。CDP 实测四种空块内容（空文本节点 / 真空块 / `<br>` / 零宽空格），只有零宽空格 U+200B 能产生真实行盒（`rects:1, h:19`）。修法：`set_block_text` 在 value 为空时写入零宽空格占位（`dom::CARET_PAD`），并在所有文本读取/序列化点统一剔除（`dom::strip_caret_pad`：`caret_offset`、`main::editable_text`、`markdown::inline_to_markdown` 的 TEXT_NODE 分支），占位符不会进入 Markdown。CDP 实测：修复前 `rects:0`，修复后光标 `x=214.7`（块 x=201，圆点后），输入字符后光标在字符之后。经验：contenteditable 里判断光标落点不能只看 outerHTML，要用 `range.getClientRects()` 看是否真有行盒；纯靠 `touch` 源码 rustc 复用缓存，判断是否更新看 `dist/*.wasm` 的 sha。
- **已修复** Web 输入 `* ` 后圆点仍出现 `[]` 勾选框（复查上一修复未覆盖的场景）：截图显示 `• [ ] ` 空任务项，根因是 `apply_markdown_shortcuts` 开头限定只处理 `data-block=paragraph`，用户在已有任务项（list 块）里输入 `* ` 不触发转换，`* ` 残留为文本且勾选框保留。放宽为 paragraph/heading/quote/list 都可转换（仅 code/table/rule 不参与）；`quote` 分支改为 `convert_tag` 转成 paragraph；`convert_tag` 统一清掉 `data-checked` 与 `.md-check`，且目标非 list 时清除 `data-list`/`data-indent`/`data-number`（原任务项转标题/引用会残留圆点）；无序列表分支清掉继承的 `data-number`。CDP 浏览器探针（ws 驱动 Chrome `--remote-debugging-port`）实测：空任务项输入 `* `→干净 bullet（无勾选、src=`- `）、任务项输入 `# `/`> `→heading/quote 无勾选无圆点、任务项回车续行仍为任务项、源码往返稳定。经验：判断 wasm 是否真更新看 `dist/*.wasm` 的 hash 是否变化，只 touch 源码 rustc 仍复用缓存；trunk serve 常占用 build lock，手动 build 需等锁释放（本次等了约 5 分钟）。
- **已修复** Web 表格空数据行高度过矮、光标溢出：根因是空 `td` 无文本节点、无行盒，高度只剩 `padding 6px + border`，约 14px，而光标约 17px。修复双管齐下：`index.html` 的 `.md-table th, .md-table td` 设 `height: 1.6em`（约 21px）+ `vertical-align: top`；`markdown.rs` 的 `TagEnd::TableCell` 给无子节点的空单元格补空文本节点（序列化仍是空串，不影响往返）。探针实测表头/空行高度均 35.8px、空单元格有文本节点、光标高 17px 完全落在单元格内（`FIT=true`），源码往返行数 3→3 不变。截图确认空数据行与表头等高。
- **已修复** Web 表格对话框修改行列数值后无法插入：根因是点击菜单项后焦点被按钮抢走，`request_table` 里的 `select()` 失效，用户在默认 2 后直接输入会拼成 23（越界被拒、对话框卡住不关）。改为给 `table-rows` / `table-cols` 各挂 `focus` 监听自动全选，确认时越界/非法值回退到默认值 2（不再 insert 20 行大表）。分隔行统一左对齐，去掉首列左对齐其余右对齐的割裂观感。补 favicon：`index.html` head 内联 `assets/rumark.svg` 的 data URI（`image/svg+xml`），不依赖 trunk 复制静态文件。探针 `execCommand('insertText')` 实测 rows/cols 输入替换默认值、插入 3×5 正确、对齐全 left、favicon 存在。注意本次 trunk serve 的 watch 未检测改动，需停掉预览服务（连同遗留 `cargo test -p rgpui` 进程）后手动 `trunk build` 再重启 serve。
- **已修复** Web 空任务列表项（含圆点/勾选框装饰的块）光标落在装饰前面的问题：`dom::set_caret` 在无文本节点时若首子元素是 `.md-check` 则把光标放到其后（root offset 1）；`markdown::finish_block` 与 `set_block_text` 给空块补空文本节点，双保险。探针读 `getSelection()` 的 `startContainer` 确认为文本节点、`beforeCheck=false`。
- **已完成** Web 查找替换：`Ctrl/⌘+F` / `Ctrl/⌘+H` 打开查找栏，`F3` / `Ctrl+⌘+G`（含 Shift 反向）在命中间循环，Enter / Shift+Enter 同样可前进后退；支持区分大小写、全词匹配与替换/全部替换，Esc 关闭。实现上把纯文本匹配抽到 `src/web/find.rs`（UTF-16 偏移口径，与 DOM Range 和 textarea selection 一致）：live 模式用 `dom::range_for` + `replace_range` 直接操作 DOM Range（不依赖 execCommand），source 模式用 `replace_source_range`，替换后同步回 Markdown。CDP 探针验证：示例文档查 `Markdown` 命中 2 处并能推进到 2/2，全部替换后 live 与 source 同步且源码往返保留；大小写（`markdown` 勾区分后无匹配）与全词（`Mark` 勾全词后无匹配）均正确。
- **已完成** Web 发布包体积优化：release wasm 从 757KB（gzip 276KB）压到 480KB（gzip 204KB），raw -37% / 传输 -26%。两手叠加：① 编译用 `size` profile（opt-level=z + fat LTO）替代默认 release（opt-level=3 + thin LTO），单这一项 757→521KB；② `index.html` 的 `<link data-trunk>` 开 `data-wasm-opt="z"` 让 trunk 调 binaryen -Oz（521→482KB）。关键坑：trunk 0.22 调 wasm-opt 时默认不带 feature flags，而 Rust std 用 `memory.copy`（bulk-memory），直接 `data-wasm-opt="z"` 会报 `[wasm-validator error] memory.copy operations require bulk memory operations` 构建失败；解法是加 `data-wasm-opt-params="--all-features"`（trunk 二进制里有这个属性，config schema 里搜不到）。试过 `RUSTFLAGS=-C target-feature=-bulk-memory` 想从源头禁掉，无效（wasm-bindgen/std 仍引入）。发布命令：`trunk build --release --cargo-profile size --no-default-features`（约 20 分钟），日常 `trunk build --no-default-features` 保持 dev profile 快速迭代。wasm-opt 后 `target_features` section 仍在（406B），虽构建期有 strip 警告但不影响运行；CDP 实测 480KB 产物渲染 11 块、工具栏、状态栏、wasmBindings、查找替换全正常，零 JS 异常。**已完成 i18n 词条裁剪**：扁平化后 i18n 归入本 crate，改共用机制已无障碍。新增 `src/i18n/{zh-CN,en-US}-web.json` 精简包，只含 Web 实际引用的 74 个 `web_` 键（从 81 个 web_ 键里再剔除 7 个全仓无引用的死键：`web_dom_on/off`、`web_editor_pane`、`web_preview_pane`、`web_hint`、`web_open_hint`、`web_table_invalid`）；`builtin_map` 用 `cfg(target_family="wasm")` 分流——wasm 内嵌精简包、桌面仍内嵌完整 427 键包，共用同一套 API。新增单测 `web_packs_are_consistent_subsets_of_builtin` 校验精简包键集两语言一致、是完整包子集、文案逐键相同、占位符一致。同时删除两个无引用死文件 `src/net/wasm.rs`、`src/update/wasm.rs`（早期"桌面编辑器编到 wasm"方案的 stub，现 wasm 下 net/update 整模块不编译，无任何 `path=` 引用）。经验：assert! 格式串里全角分号 `；` 紧跟 `{` 会被 rustc 误判为格式符起始并报 `invalid format string`，改用半角逗号即可。产物 raw 480→432KB、gzip 204→188KB。
- **已修复** 直接 `trunk serve` / `trunk build`（不带 `--no-default-features`）构建失败：`tree-sitter 0.26.12` 在 wasm32 下被 `tree-sitter-language 0.1.9` 的 `#error` 拒绝（要求升级到 0.27+）。根因不是版本问题，而是默认 features（`code-highlight-core` 等）把 tree-sitter 拉进了 wasm 编译——Web 端本就不需要代码高亮。解法：`index.html` 的 `<link data-trunk rel="rust">` 加 `data-cargo-no-default-features`（trunk 0.22 属性名带 `cargo-` 前缀，不是 `data-no-default-features`），让所有 trunk 命令自动带 `--no-default-features`。注意区分：`data-wasm-opt-params="--all-features"` 是 wasm-opt 工具参数（过 bulk-memory 校验用），与 Cargo features 无关，别删。验证：从 trunk 源码 `pipelines/rust/mod.rs` 确认属性名 → 清掉残留的 `trunk.exe serve`（PID 23584，构建失败仍占锁）→ 不带任何参数跑 `trunk build -v` 与 `trunk serve -v`，cargo args 日志均显示 `--no-default-features`、无 `Compiling tree-sitter`、构建 `success`、serve 正常监听 8081。
- **已完成** Web 表格支持对已有表格增删行列（桌面端早有 6 个动作，Web 之前只能插入整表）：新增 `dom::table_cell_context(range)` 从右键时光标所在 Range 向上定位 `td/th`、`tr`、`tbody` 及行列索引；右键菜单加 `data-scope="table"` 一组操作（上/下行、左/右列、删行、删列、删表），`show_context_menu` 判断 `saved_range` 在表格内时显示；`edit_table` 直接操作 DOM——插行克隆表头列数建空 `td`（带空文本节点供光标落脚、可编辑），插列逐行插入并让表头继承相邻列 `data-align`，删表头行/最后一列做保护，操作后 `sync_from_editor` 回写 Markdown。注意 web-sys 的 `HtmlCollection` 无 `iter()`，加 `dom::element_children` 统一转 Vec；`insert_before` 第二参要 `Option<&Node>`。CDP 探针实测：右键菜单在表格内正确显示，下方插行 3→4、右插列 2→3、删行 4→3、删列 3→2，Markdown 同步正确。
- **已完成** Web 本地图片引入（对齐桌面端"直接引入本地图片"）：核心矛盾是浏览器沙箱读不到本地相对路径 `![](./x.png)`。解法是转内嵌 `data:` URI：① `Tag::Image` 渲染分流——`data:image/`/`http(s):`/`blob:` 来源渲染真实 `<img>`（bin 用 `create_element("img")` + `set_attribute("src")`，无需加 `HtmlImageElement` feature），本地路径降级为「图片: 文件名」占位（`data-src` 保留原路径保证序列化往返）；`TagEnd::Image` 不再 clear 重建，只补 `data-alt`/`img.alt`。② 两个引入入口：拖入图片文件（FileReader `read_as_data_url`）与工具栏「插入图片」按钮（`web_image_picker` 多选），都走 `insert_inline_image`——live 模式插图片块、source 模式插光标处；文件名转义 `]``[` `\` 与 `)` 防破坏 Markdown 语法。③ CSS：`.md-image img { max-width:100%; height:auto }`，占位样式用 `:not(:has(img))` 只作用于无图容器。CDP 探针实测：data URI 与网络图渲染成真实 img（alt 正确）、本地路径显示占位文字、切回源码三种 URL 全部原样保留。新增 i18n 键 `web_ctx_{row,col}_*`/`web_ctx_table_delete`/`web_status_image_inserted`/`web_insert_image`（四份 JSON 同步，全量 436 键 / web 精简 83 键）。

- **已完成** 取消 workspace、扁平化为单 crate：rumark-core 只剩一个消费者（rumark），独立 crate 已无价值（还导致 rgpui 依赖重复声明、两份 i18n JSON 不同步——core 427 键 vs 主 crate 346 键残留）。把 `crates/rumark/src` 全部 git mv 到根 `src/`，core 的 `app_identity.rs` / `text_offsets.rs` 直接并入 `src/`，i18n 合并为 `src/i18n/mod.rs`（core 主体，含权威 427 键 JSON）+ `src/i18n/desktop.rs`（原主 crate 扩展层，依赖 config/atomic_file，cfg(not(wasm)) 门控）。`build.rs` / `index.html` / `Trunk.toml` 移到根，build.rs 的 `../../assets` 改 `assets`；测试里 `include_str!` 的相对层级相应减级。根 Cargo.toml 移除 workspace members 与 path 依赖，合并 core 依赖到通用段；wasm 段补 `rgpui(default-features=false)` + anyhow（i18n 层需要）。11 处 `rumark_core::` 引用改为 `crate::`；wasm 下 i18n 未用 API 用 `cfg_attr(wasm, allow(dead_code))` 放行。验证全绿：fmt、原生 clippy、wasm clippy（均 -D warnings）、test、双平台 check。经验：bin crate 里 pub 项也会触发 dead_code 警告（区别于 lib），跨平台共享模块要给未用侧放行。
- **已修复** Web 默认主题改为白色（`restore_theme` fallback 与 `index.html` 的 `body[data-theme]` / `color-scheme` 同步改 light）。排查中发现并修复多处 Markdown 双向转换缺陷：① pulldown-cmark 0.13 的 `ENABLE_GFM` 只含 blockquote 标签，表格/任务列表/删除线需显式开启，否则所见即所得区显示 Markdown 字面量；② `Tag::List(None)`（无序）被 `unwrap_or(1)` 当成从 1 开始的有序列表，改用 0 占位区分；③ `TagEnd::Item` 在 `finish_block()` 前清空 `checked`，导致任务勾选标记丢失；④ `Tag::TableHead` 的行未被 append，表头缺失。另 `to_markdown` 在表格前后补空行，否则二次解析表格会退化成段落。DOM 探针验证：无序列表=bullet、任务 checked=1/0、表格两行含表头，源码↔编辑区往返稳定。

## 2. 待决事项（需要拍板）

暂无。

## 3. 待办任务（可直接执行）

暂无。

**别误改（已确认无问题）**：光标闪烁已睡到边界、滚动条淡出是一次性定时器、拖拽自动滚动仅拖拽期 16ms 运行、右键 / 图片菜单轻量、PDF `wrap_text` 为 O(n)、DOCX 不加载字体文件；渲染「先分组后建元素」两趟 + 只为视口内行建元素的优化已在位。

## 5. 验证流程（每次改完照跑）

```pwsh
cargo fmt --check
cargo clippy -p rumark --all-targets          # 期望 0 warning
cargo test -p rumark                          # 当前基线 1094 passed / 0 failed / 10 ignored
cargo check -p rumark --no-default-features   # 期望少量既有 warning
git diff --check -- 'src/*.rs' 'AGENTS.md'    # 期望无输出
```

- 测试总量会随用例增删变化，比较时以「失败数为 0」为准。
- 所有 `.rs` 必须是 **CRLF 无 BOM**（校验：LF 计数 == CR 计数，首字节不是 `EF BB BF`）。

## 6. 已知陷阱（踩过的坑）

1. **edit 工具偶发把整文件写成 LF**：发现后按字节转回（不要用文本读写）：

   ```pwsh
   $p = 'src/xxx.rs'
   $b = [IO.File]::ReadAllBytes($p)
   $o = New-Object System.Collections.Generic.List[byte]
   foreach($x in $b){ if($x -eq 10){ $o.Add(13); $o.Add(10) } else { $o.Add($x) } }
   [IO.File]::WriteAllBytes($p, $o.ToArray())
   ```

   新文件（`write` 工具创建）默认也是 LF，同样要转。
2. **禁止**用 PowerShell `Get-Content` / `Set-Content` 改源码文件 —— 本会话曾因此毁掉 `src/editor/source_mapping.rs` 的换行，只能去 opencode 快照仓按字节抢救。取 git 内文件请用 `cmd /c "git show HEAD:path > file"`。
3. **`cargo fmt` 会把被改写的文件落成 LF**（`cargo fmt --check` 不会）——跑完 `cargo fmt` 要按第 6.1 条转回 CRLF。
4. 跨块复制/删除的源码映射：任何字符串切片/替换都要经 `normalize_utf8_range` + `get()` 兜底（多字节 UTF-8 文本），不要按 usize 裸切。
5. 表格是**唯一**没有自身 `SourceTargetMapping` 的块（只推单元格映射），整表复制走 `src/editor/selection.rs` 的回退分支，改动表格相关映射时两边都要看。
6. `rgpui` / `rgpui-platform` 现为 git 源码（见第 1 节）：四处依赖要一起改，并保留 `[patch.crates-io]` 指向同一 git 源，否则 rgpui-extra 会拉入 crates.io 版造成双版本类型冲突。
7. 行内强调：`has_closing_delimiter` 预扫描与 `parse_until` 的闭合判定**必须共用 `emphasis_close_at`**，且递归解析前要 `builder.checkpoint`、闭不上时 `builder.rollback`。两者任一失配都会让未闭合区间的正文被外层重放，产出重复文本并且**保存即把重复写进文件**（`__foo__bar` 曾写出三段）。口径对齐只挡住扁平场景，区间内还有更短的嵌套分隔符时预扫描必然偏乐观，回滚才是兜底。已知与规范的偏差逐条写在 `commonmark_emphasis_documented_deviations`，新增偏差要写明原因。
8. 实机脚本合成 Shift：`keybd_event` 送 Shift 时 `GetAsyncKeyState` / `GetKeyState` 偶发拿不到修饰键，Shift+方向键会退化成单键；改用 `System.Windows.Forms.SendKeys` 的 `"+{RIGHT}"`。键盘行为以 `cx.simulate_keystrokes` 的单测为准。

## 7. 参考

- `AGENTS.md`：项目约定、构建/验证顺序、结构与平台注意事项。
- `docs/render-sample.md`：手动渲染回归样本。
- 本轮改动涉及的核心文件：`src/app_menu.rs`、`src/components/actions.rs`、`src/config/mod.rs`、`src/config/preferences.rs`、`src/editor/events.rs`、`src/editor/image_menu.rs`、`src/i18n/mod.rs`、`src/i18n/zh-CN.json`、`src/i18n/en-US.json`、`src/main.rs`、`src/net/mod.rs`、`src/theme/mod.rs`、`src/update.rs`；删除 `src/notifications.rs`。
