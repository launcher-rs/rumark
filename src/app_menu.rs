//! 原生应用菜单、应用级动作与窗口关闭路由。
//!
//! 本模块负责构造菜单与操作当前编辑器窗口的动作，退出动作会路由到当前窗口，
//! 以便该窗口的未保存更改对话框保持最终决定权。

use std::path::{Path, PathBuf};

use rgpui::*;

use crate::app_identity::RUMARK_APP_ID;
use crate::components::{
    AddLanguageConfig, AddThemeConfig, CheckForUpdates, ClearRecentFiles, CloseWindow,
    CopyRichGeneric, CopyRichToutiao, CopyRichWechat, CopyRichZhihu, ExportDocx, ExportEpub,
    ExportHtml, ExportPdf, ImportDocx, ImportHtml, InstallCliTool, MergeWindowInto, NewDocument,
    NewWindow, NoRecentFiles, OpenFile, OpenFolder, OpenPreferences, OpenRecentFile,
    QuitApplication, SaveDocument, SaveDocumentAs, SelectLanguage, SelectNextTab,
    SelectPreviousTab, SelectTheme, ShowAbout, ShowAttachments, ShowVersionHistory,
    SplitTabToNewWindow, ToggleFocusMode, ToggleMultiTabMode, ToggleSnapshotRecording,
    ToggleTypewriterMode, ToggleViewMode, ToggleWorkspace, UninstallCliTool,
};
#[cfg(not(feature = "tui"))]
use crate::config::open_preferences_window;
use crate::config::{
    ConfigRecoveryReason, PendingConfigRecovery, apply_configured_language, apply_configured_theme,
    clear_recent_files, import_language_config_and_select, import_theme_config_and_select,
    read_recent_files, record_recent_file, remove_recent_file,
};
#[cfg(not(target_os = "android"))]
use crate::editor::EditorTabs;
#[cfg(all(feature = "gui", not(target_os = "android")))]
use crate::editor::SessionStart;
use crate::editor::{Editor, read_error_detail, read_markdown_file};
use crate::i18n::I18nManager;
#[cfg(any(target_os = "macos", test))]
use crate::i18n::I18nSnapshot;
#[cfg(not(target_os = "android"))]
use rgpui::WindowDecorations;
#[cfg(not(target_os = "android"))]
use rgpui::title_bar::TitleBar;
use rgpui::{WindowBackgroundAppearance, WindowBounds, WindowOptions};

/// 所有窗口共用的选项基座：`TitleBar` 组件基座（透明标题栏 + 组件接管拖拽），
/// 叠加应用标识、窗口几何、不透明背景与客户端装饰。
/// 任务栏标题不在选项里带（组件基座默认无标题），运行时由各窗口经
/// `set_window_title` 设置。
/// macOS 后端忽略装饰选项，故常置 Client 全平台统一。
pub(crate) fn rumark_window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    // Android 顶栏由应用自绘（移动端 AppBar），不注入桌面 TitleBar 选项；
    // 桌面走框架 TitleBar 基座（透明标题栏 + 组件接管拖拽）。
    #[cfg(target_os = "android")]
    let mut options = rgpui::components::AppBar::window_options();
    #[cfg(not(target_os = "android"))]
    let mut options = TitleBar::window_options();
    options.app_id = Some(RUMARK_APP_ID.to_string());
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    options.window_background = WindowBackgroundAppearance::Opaque;
    #[cfg(not(target_os = "android"))]
    {
        options.window_decorations = Some(WindowDecorations::Client);
        options.titlebar = Some(TitleBar::title_bar_options());
    }
    #[cfg(target_os = "android")]
    {
        options.window_decorations = None;
        options.titlebar = None;
    }
    options
}

/// 平台菜单生命周期钩子共用的应用菜单状态。
#[derive(Default)]
pub(crate) struct MenuState {
    window_closed_subscription: Option<Subscription>,
}

impl Global for MenuState {}

/// Android 端自绘菜单弹层的数据源。
///
/// 平台层在 Android 上不保存原生菜单（`Platform::get_menus` 恒为 `None`），
/// 因此 `install_menus` 把构建好的菜单转成 `OwnedMenu` 存到这里，
/// 供 `editor::mobile` 的菜单弹层读取。桌面端不写入此全局，
/// 定义在所有平台保留是为了 `editor::mobile` 能全平台编译。
#[derive(Default)]
pub(crate) struct MobileMenus(pub(crate) Vec<OwnedMenu>);

impl Global for MobileMenus {}

/// 「视图」菜单的当前勾选状态，由活动编辑器在切换相关模式时同步。
///
/// 菜单是应用级全局数据，而专注 / 打字机 / 视图模式 / 工作区是窗口级状态；
/// 这里保留最近一次同步的值，让「视图」菜单能显示勾选与「退出专注模式」
/// 这类动态文案，而不是永远只有「切换…」。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewMenuState {
    pub(crate) focus_mode: bool,
    pub(crate) typewriter_mode: bool,
    pub(crate) source_view: bool,
    pub(crate) workspace_open: bool,
    pub(crate) multi_tab_enabled: bool,
    pub(crate) snapshot_enabled: bool,
}

impl Global for ViewMenuState {}

/// 同步「视图」菜单状态；状态变化时重建菜单让勾选与文案立即更新。
pub(crate) fn sync_view_menu_state(cx: &mut App, state: ViewMenuState) {
    let changed = !cx.has_global::<ViewMenuState>() || *cx.global::<ViewMenuState>() != state;
    if !changed {
        return;
    }
    cx.set_global(state);
    // 极简上下文（部分单测）可能尚未初始化 i18n 或主题全局，此时只记录状态。
    if cx.has_global::<I18nManager>() && cx.has_global::<Theme>() {
        install_menus(cx);
    }
}

fn sync_global_settings_menu_state(cx: &mut App) {
    let mut state = if cx.has_global::<ViewMenuState>() {
        *cx.global::<ViewMenuState>()
    } else {
        ViewMenuState::default()
    };
    state.multi_tab_enabled = crate::config::EditorSettings::multi_tab_enabled(cx);
    state.snapshot_enabled = crate::config::EditorSettings::snapshot_recording_enabled(cx);
    sync_view_menu_state(cx, state);
    install_menus(cx);
    cx.refresh_windows();
}

/// 正在逐窗处理的应用退出请求。
#[derive(Default)]
pub(crate) struct PendingApplicationQuit(bool);

impl Global for PendingApplicationQuit {}

/// 编辑器窗口句柄的统一轻量包装。
///
/// 桌面端窗口根视图是 `EditorTabs`，Android 与测试中的独立窗口根视图是 `Editor`；
/// `update` 每次调用时解析窗口当前激活的子编辑器（`Editor` 根则返回根实体），
/// 让调用方不必关心底层是标签容器还是单视图，也不必在切换标签后重新拿句柄。
#[derive(Clone, Copy)]
pub(crate) struct EditorHandle {
    window: AnyWindowHandle,
}

impl EditorHandle {
    fn from_any(window: AnyWindowHandle) -> Self {
        Self { window }
    }

    #[cfg(test)]
    pub(crate) fn window_id(&self) -> WindowId {
        self.window.window_id()
    }

    pub(crate) fn update<C, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>) -> R,
    ) -> anyhow::Result<R>
    where
        C: AppContext,
    {
        let window = self.window;
        window.update(cx, move |root_view, window, app| {
            let editor_entity = active_editor_entity_from_root(root_view, app)
                .expect("editor window root view should contain an editor entity");
            editor_entity.update(app, |editor, cx| update(editor, window, cx))
        })
    }
}

impl From<EditorHandle> for AnyWindowHandle {
    fn from(handle: EditorHandle) -> Self {
        handle.window
    }
}

/// 从窗口根视图 `AnyView` 解出当前激活的 `Entity<Editor>`（兼容框架 `Root` 包装层）。
pub(crate) fn active_editor_entity_from_root(
    root_view: AnyView,
    cx: &App,
) -> Option<Entity<Editor>> {
    let inner = if let Ok(root) = root_view.clone().downcast::<Root>() {
        root.read(cx).view().clone()
    } else {
        root_view
    };
    if let Ok(editor) = inner.clone().downcast::<Editor>() {
        return Some(editor);
    }
    #[cfg(not(target_os = "android"))]
    if let Ok(tabs) = inner.downcast::<EditorTabs>() {
        return Some(tabs.read(cx).active_editor_entity());
    }
    None
}

/// 取指定窗口当前激活的子编辑器实体。
pub(crate) fn active_editor_entity_in_window(
    window: AnyWindowHandle,
    cx: &App,
) -> Option<Entity<Editor>> {
    #[cfg(not(target_os = "android"))]
    if let Some(tabs) = window.downcast::<EditorTabs>() {
        return tabs
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .ok();
    }
    window
        .downcast::<Editor>()
        .and_then(|editor| editor.entity(cx).ok())
}

/// 枚举全部仍打开的编辑器实体（桌面含每个窗口的所有标签），返回其所属窗口句柄。
///
/// 供跨标签/跨窗口查找已打开文件（如双向链接去重、拖入测试断言）使用。
/// 内部走 `AnyWindowHandle::update` + `Entity::read_with` 而非 `App::read_window`：
/// 当某个窗口正处于借用栈上时 `update` 返回 Err 跳过该窗口（不 panic），避免调用方在
/// 窗口更新回调内（如 `follow_wiki_link`）触发 `read_window` 的不变量断言。
pub(crate) fn all_open_editor_entities(cx: &mut App) -> Vec<(AnyWindowHandle, Entity<Editor>)> {
    let mut result = Vec::new();
    for window in cx.windows() {
        let _ = window.update(cx, |root_view, _window, app| {
            let inner = if let Ok(root) = root_view.clone().downcast::<Root>() {
                root.read(app).view().clone()
            } else {
                root_view
            };
            #[cfg(not(target_os = "android"))]
            if let Ok(tabs) = inner.clone().downcast::<EditorTabs>() {
                let entities = tabs.read_with(app, |tabs, _| tabs.all_editor_entities());
                for entity in entities {
                    result.push((window, entity));
                }
                return;
            }
            if let Ok(editor) = inner.downcast::<Editor>() {
                result.push((window, editor));
            }
        });
    }
    result
}

/// 是否为编辑器根窗口（桌面多标签根或独立 `Editor` 根）。
fn is_editor_root_window(window: AnyWindowHandle) -> bool {
    #[cfg(not(target_os = "android"))]
    if window.downcast::<EditorTabs>().is_some() {
        return true;
    }
    window.downcast::<Editor>().is_some()
}

/// 按给定 Markdown 内容与可选路径打开编辑器窗口。
///
/// 桌面端根视图为 `EditorTabs`（首个标签即本文档）；Android 单窗口下原位替换当前编辑器文档。
pub(crate) fn open_editor_window(
    cx: &mut App,
    markdown: String,
    file_path: Option<PathBuf>,
) -> EditorHandle {
    #[cfg(target_os = "android")]
    {
        // Android 平台只有一个原生窗口：再次 `cx.open_window` 会把同一个原生窗口
        // 包装成第二个 Window<Editor> 实体（旧实体仍留在 `cx.windows()`，后续菜单
        // 动作命中旧文档，导出/保存都作用在看不见的旧窗口上）。所以单窗口下改为
        // 原位替换当前编辑器的文档，不再创建第二个窗口实体。
        if let Some(handle) = single_editor_window(cx) {
            let _ = handle.update(cx, move |editor, window, cx| {
                window.activate_window();
                if let Some(path) = file_path {
                    editor.request_dropped_markdown_replace(path, window, cx);
                } else if markdown.len() >= crate::editor::DEFERRED_LOAD_THRESHOLD {
                    editor.defer_large_document_load(markdown, None, cx);
                } else {
                    editor.replace_document_from_markdown(markdown, None, cx);
                }
            });
            return EditorHandle::from_any(handle.into());
        }
    }
    let (initial_markdown, deferred_markdown) =
        if markdown.len() >= crate::editor::DEFERRED_LOAD_THRESHOLD {
            (
                cx.global::<I18nManager>()
                    .snapshot()
                    .t("message_loading_document", &[]),
                Some(markdown),
            )
        } else {
            (markdown, None)
        };
    let deferred = deferred_markdown.is_some();
    let initial_file_path = if deferred { None } else { file_path.clone() };
    let deferred_path = file_path;
    let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
    let handle = cx
        .open_window(rumark_window_options(bounds), move |window, cx| {
            #[cfg(not(target_os = "android"))]
            {
                let window_handle = window.window_handle();
                cx.new(move |cx| {
                    EditorTabs::new(window_handle, initial_markdown, initial_file_path, cx)
                })
            }
            #[cfg(target_os = "android")]
            {
                let _ = window;
                cx.new(move |cx| Editor::from_markdown(cx, initial_markdown, initial_file_path))
            }
        })
        .unwrap();

    #[cfg(not(target_os = "android"))]
    handle
        .update(cx, move |tabs, window, cx| {
            window.activate_window();
            tabs.force_install_close_guard(window, cx);
            let editor = tabs.active_editor_entity();
            editor.update(cx, |editor, cx| {
                show_pending_config_recovery(cx, window);
                if let Some(markdown) = deferred_markdown {
                    editor.defer_large_document_load(markdown, deferred_path, cx);
                }
            });
        })
        .expect("newly opened editor window should be updateable");
    #[cfg(target_os = "android")]
    handle
        .update(cx, move |editor, window, cx| {
            window.activate_window();
            editor.force_install_close_guard(cx, window);
            show_pending_config_recovery(cx, window);
            if let Some(markdown) = deferred_markdown {
                editor.defer_large_document_load(markdown, deferred_path, cx);
            }
        })
        .expect("newly opened editor window should be updateable");

    EditorHandle::from_any(handle.into())
}

/// 启动路径打开文件：先出窗显示加载态，后台读取完成后再载入文档。
///
/// 读取失败由编辑器侧弹窗说明原因并保持空文档，不关联原路径。
pub(crate) fn open_editor_window_loading(cx: &mut App, file_path: PathBuf) -> EditorHandle {
    #[cfg(target_os = "android")]
    {
        // Android 单窗口：已有编辑器时在原窗口异步载入，避免叠出第二个窗口实体。
        if let Some(handle) = single_editor_window(cx) {
            let _ = handle.update(cx, move |editor, window, cx| {
                window.activate_window();
                let window_handle = window.window_handle();
                editor.load_document_from_path_async(file_path, window_handle, cx);
            });
            return EditorHandle::from_any(handle.into());
        }
    }
    let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
    let handle = cx
        .open_window(rumark_window_options(bounds), move |window, cx| {
            #[cfg(not(target_os = "android"))]
            {
                let window_handle = window.window_handle();
                cx.new(move |cx| EditorTabs::new(window_handle, String::new(), None, cx))
            }
            #[cfg(target_os = "android")]
            {
                let _ = window;
                cx.new(|cx| Editor::from_markdown(cx, String::new(), None))
            }
        })
        .unwrap();

    #[cfg(not(target_os = "android"))]
    handle
        .update(cx, move |tabs, window, cx| {
            window.activate_window();
            tabs.force_install_close_guard(window, cx);
            let editor = tabs.active_editor_entity();
            editor.update(cx, |editor, cx| {
                show_pending_config_recovery(cx, window);
                let window_handle = window.window_handle();
                editor.load_document_from_path_async(file_path, window_handle, cx);
            });
        })
        .expect("newly opened editor window should be updateable");
    #[cfg(target_os = "android")]
    handle
        .update(cx, move |editor, window, cx| {
            window.activate_window();
            editor.force_install_close_guard(cx, window);
            show_pending_config_recovery(cx, window);
            let window_handle = window.window_handle();
            editor.load_document_from_path_async(file_path, window_handle, cx);
        })
        .expect("newly opened editor window should be updateable");

    EditorHandle::from_any(handle.into())
}

/// 展示启动时的配置恢复提示。
///
/// 配置文件损坏或版本高于当前构建时，启动流程已备份原文件并重建默认配置，
/// 此处告知用户备份位置，否则用户只会看到键位、主题与语言"没生效"，而不知原配置已被移走。
fn show_pending_config_recovery(cx: &mut Context<Editor>, window: &mut Window) {
    let Some(recovery) = PendingConfigRecovery::take(cx) else {
        return;
    };
    let i18n = cx.global::<I18nManager>().snapshot();
    let (title_key, message_key) = match recovery.reason {
        ConfigRecoveryReason::Damaged => (
            "message_config_damaged_title",
            "message_config_damaged_message",
        ),
        ConfigRecoveryReason::FutureVersion => (
            "message_config_version_title",
            "message_config_version_message",
        ),
    };
    let title = i18n.t(title_key, &[]);
    let damaged_path = recovery.damaged_path.display().to_string();
    let backup_path = recovery.backup_path.display().to_string();
    let detail = i18n.t(
        message_key,
        &[("path", &damaged_path), ("backup", &backup_path)],
    );
    let ok = i18n.t("dialog_ok", &[]);
    let buttons = [ok.as_str()];
    let prompt = window.prompt(PromptLevel::Critical, &title, Some(&detail), &buttons, cx);
    cx.spawn(async move |_this, _cx| {
        let _ = prompt.await;
    })
    .detach();
}

/// 启动时检测异常退出留下的草稿，弹窗询问是否恢复。
///
/// 由 `main.rs` 在创建首个启动窗口后调用；`session_start` 来自 `begin_session`
/// 对上次会话标记及 PID 存活状态的判定：只有标记对应进程已退出才提示恢复；
/// 干净启动时静默清掉竞态残留草稿；若检测到另一个实例仍在运行，则完全不碰草稿。
/// 无论用户选择恢复还是丢弃，都清空草稿目录，避免同批草稿反复提示。
/// 恢复的草稿标记为未保存，提示用户重新保存到目标文件。
#[cfg(all(feature = "gui", not(target_os = "android")))]
pub(crate) fn offer_draft_recovery(cx: &mut App, session_start: SessionStart) {
    let Ok(dirs) = crate::config::RumarkConfigDirs::from_system() else {
        return;
    };
    match session_start {
        SessionStart::Clean => {
            crate::editor::clear_drafts(&dirs);
            return;
        }
        SessionStart::Concurrent => return,
        SessionStart::Unclean => {}
    }
    let drafts = crate::editor::read_drafts(&dirs);
    if drafts.is_empty() {
        return;
    }
    let Some(window) = cx.active_window().or_else(|| fallback_editor_window(cx)) else {
        return;
    };
    cx.spawn(async move |cx| {
        let _ = window.update(cx, |_view, window, cx| {
            let i18n = cx.global::<I18nManager>().snapshot();
            let title = i18n.t("message_recover_draft_title", &[]);
            let count = drafts.len().to_string();
            let detail = i18n.t("message_recover_draft_detail", &[("count", &count)]);
            let recover = i18n.t("dialog_recover_draft", &[]);
            let discard = i18n.t("dialog_discard_draft", &[]);
            let buttons = [recover.as_str(), discard.as_str()];
            let prompt = window.prompt(PromptLevel::Info, &title, Some(&detail), &buttons, cx);
            cx.spawn(async move |cx| {
                // 按钮 0 = 恢复草稿；其余（丢弃或弹窗关闭）一律清空草稿。
                let recover = matches!(prompt.await, Ok(0));
                cx.update(move |cx| {
                    if recover {
                        for draft in drafts {
                            let handle = open_editor_window(cx, draft.content, draft.source_path);
                            let _ = handle.update(cx, |editor, _window, cx| {
                                editor.mark_dirty(cx);
                            });
                        }
                    }
                    crate::editor::clear_drafts(&dirs);
                });
            })
            .detach();
        });
    })
    .detach();
}

/// 处理单实例激活请求：已在某窗口打开的文档直接聚焦该窗口（Typora 式行为），
/// 否则在已有实例中打开，不再启动第二个进程、也不触发草稿恢复判定。
#[cfg(all(
    feature = "gui",
    not(target_os = "android"),
    not(target_family = "wasm")
))]
pub(crate) fn handle_activate_request(cx: &mut App) {
    let Ok(dirs) = crate::config::RumarkConfigDirs::from_system() else {
        return;
    };
    let mut request_files: Vec<PathBuf> = std::fs::read_dir(dirs.root())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("activate-request-"))
        })
        .collect();
    // 按文件名排序，保证快速连续启动时按发出顺序处理。
    request_files.sort();
    let mut had_request = false;
    let mut paths: Vec<String> = Vec::new();
    for request_file in request_files {
        if let Ok(text) = std::fs::read_to_string(&request_file) {
            had_request = true;
            let _ = std::fs::remove_file(&request_file);
            paths.extend(serde_json::from_str::<Vec<String>>(&text).unwrap_or_default());
        }
    }
    if !had_request {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        }
        return;
    }
    if paths.is_empty() {
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        }
        return;
    }
    for raw in paths {
        let path = PathBuf::from(raw);
        // TUI 单窗口语义下不按窗口查找已打开文档，统一由 open_file_preferring_blank_window
        // 在当前窗口的标签页中判重/打开。
        #[cfg(not(feature = "tui"))]
        if focus_open_document(cx, &path) {
            continue;
        }
        open_file_preferring_blank_window(cx, path, cx.active_window());
    }
}

/// 指定文档已在某个窗口（含标签页）打开时激活该窗口与对应标签并返回 true。
#[cfg(all(
    not(feature = "tui"),
    not(target_os = "android"),
    not(target_family = "wasm")
))]
pub(crate) fn focus_open_document(cx: &mut App, path: &Path) -> bool {
    let Some((window, entity)) = all_open_editor_entities(cx)
        .into_iter()
        .find(|(_, entity)| entity.read_with(cx, |editor, _| editor.document_path() == Some(path)))
    else {
        return false;
    };
    activate_open_document(&window, &entity, cx);
    true
}

/// 激活已打开指定文档的窗口及其标签（供拖拽/外部打开延后调用，避免事件分发期重入）。
#[cfg(all(
    not(feature = "tui"),
    not(target_os = "android"),
    not(target_family = "wasm")
))]
pub(crate) fn activate_open_document(
    window: &AnyWindowHandle,
    entity: &Entity<Editor>,
    cx: &mut App,
) {
    if let Some(tabs_window) = window.downcast::<EditorTabs>() {
        let target = entity.clone();
        let _ = tabs_window.update(cx, |tabs, window, cx| {
            debug_assert!(
                tabs.all_editor_entities().contains(&target),
                "activate_open_document entity does not belong to the given window"
            );
            tabs.activate_entity_tab(&target, window, cx);
            window.activate_window();
        });
    } else {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
}

/// 只读查找已打开 `path` 的编辑器（排除 `exclude` 实体），供窗口事件分发期间判重。
///
/// 与 `all_open_editor_entities` 不同，这里不 `update` 任何窗口，避免事件栈内重入。
#[cfg(all(
    not(feature = "tui"),
    not(target_os = "android"),
    not(target_family = "wasm")
))]
pub(crate) fn find_open_document_readonly(
    cx: &App,
    path: &Path,
    skip_window: Option<AnyWindowHandle>,
    exclude: Option<rgpui::EntityId>,
) -> Option<(AnyWindowHandle, Entity<Editor>)> {
    for window in cx.windows() {
        if skip_window == Some(window) {
            continue;
        }
        if let Some(tabs) = window.downcast::<EditorTabs>() {
            let found = tabs
                .read_with(cx, |tabs, _| {
                    tabs.all_editor_entities().into_iter().find(|editor| {
                        Some(editor.entity_id()) != exclude
                            && editor.read_with(cx, |candidate, _| {
                                candidate.document_path() == Some(path)
                            })
                    })
                })
                .ok()
                .flatten();
            if let Some(entity) = found {
                return Some((window, entity));
            }
        }
    }
    None
}

/// 在新窗口中打开指定文件。
pub(crate) fn open_file_in_new_window(cx: &mut App, path: &Path) -> anyhow::Result<()> {
    let markdown = read_markdown_file(path)?;
    open_editor_window(cx, markdown, Some(path.to_path_buf()));
    record_recent_file_and_refresh(path, cx);
    Ok(())
}

/// 把文档读取失败提示到指定窗口。
pub(crate) fn show_read_failure_prompt(
    window: Option<AnyWindowHandle>,
    path: &Path,
    err: &anyhow::Error,
    cx: &mut App,
) {
    let i18n = cx.global::<I18nManager>().snapshot();
    let title = i18n.t("message_open_failed", &[]);
    let detail = read_error_detail(err, path, &i18n);
    show_window_prompt(window, &title, &detail, cx);
}

/// 若当前活动窗口是「用户尚未输入任何内容的空白编辑器」，则把文件就地载入该窗口。
///
/// 返回是否已复用当前窗口（`false` 表示调用方应改为新建窗口）。
/// 读取失败时不会改动窗口状态，交由调用方按新建窗口路径统一报错。
fn try_load_into_active_blank_window(cx: &mut App, path: &Path) -> bool {
    #[cfg(not(target_os = "android"))]
    if let Some(window) = cx
        .active_window()
        .and_then(|window| window.downcast::<EditorTabs>())
    {
        // 关闭多标签时，尚未编辑的空白窗口应就地载入文件，而不是额外留一个空窗。
        let target = window.read_with(cx, |tabs, cx| {
            (tabs.all_editor_entities().len() == 1)
                .then(|| tabs.active_editor_entity())
                .filter(|editor| editor.read_with(cx, |editor, cx| editor.is_blank_document(cx)))
        });
        let Ok(Some(editor_entity)) = target else {
            return false;
        };
        let path = path.to_path_buf();
        let window_handle: AnyWindowHandle = window.into();
        editor_entity.update(cx, |editor, cx| {
            editor.load_document_from_path_async(path, window_handle, cx);
        });
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return true;
    }
    let Some(window) = cx
        .active_window()
        .and_then(|window| window.downcast::<Editor>())
    else {
        return false;
    };
    let blank = window
        .read_with(cx, |editor, cx| editor.is_blank_document(cx))
        .unwrap_or(false);
    if !blank {
        return false;
    }

    let path = path.to_path_buf();
    window
        .update(cx, |editor, window, cx| {
            if editor.replace_document_from_path(&path, cx).is_ok() {
                window.set_window_edited(false);
                window.activate_window();
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
}

/// 打开单个文件：桌面多标签窗口优先去重/复用空白标签/新标签打开；独立空窗口就地复用，否则新建窗口。
///
/// 载入经 `spawn` 延后，避免菜单动作分发期间活动窗口被 take 导致同步
/// `update` 失败（与 `with_active_editor` 同款处理）；错误提示定位到
/// 调用时记录的目标窗口。
pub(crate) fn open_file_preferring_blank_window(
    cx: &mut App,
    path: PathBuf,
    error_window: Option<AnyWindowHandle>,
) {
    // 与拖动标签共用同一条单实例规则：同一文件已在任意窗口打开时只激活它，
    // 不新建标签/窗口，避免同一文件出现多个可写窗口互相覆盖。
    #[cfg(all(
        not(feature = "tui"),
        not(target_os = "android"),
        not(target_family = "wasm")
    ))]
    if let Some((existing_window, existing_entity)) =
        find_open_document_readonly(cx, &path, None, None)
    {
        cx.defer(move |app| {
            activate_open_document(&existing_window, &existing_entity, app);
        });
        record_recent_file_and_refresh(&path, cx);
        return;
    }
    cx.spawn(async move |cx| {
        cx.update(move |cx| {
            #[cfg(not(target_os = "android"))]
            if crate::config::EditorSettings::multi_tab_enabled(cx) || cfg!(feature = "tui") {
                // 启用多标签时，优先在活动窗口按标签策略打开（已在其它标签打开则切过去，
                // 空白标签就地载入，否则新开一个标签）；若活动窗口不是编辑器窗口
                // （如偏好设置），复用任意一个已打开的多标签窗口，避免双击/外部打开
                // 意外另起新窗口。
                let mut candidates: Vec<WindowHandle<EditorTabs>> = Vec::new();
                if let Some(tabs) = cx
                    .active_window()
                    .and_then(|window| window.downcast::<EditorTabs>())
                {
                    candidates.push(tabs);
                }
                // 活动窗口不可用（如激活请求阶段焦点未定）时，按最近激活顺序挑选
                // 编辑器窗口，而不是按创建顺序随便取一个。
                for window in crate::editor::window_order::WindowActivationOrder::ordered(cx) {
                    if let Some(tabs) = window.downcast::<EditorTabs>()
                        && !candidates.contains(&tabs)
                    {
                        candidates.push(tabs);
                    }
                }
                for window in cx.windows() {
                    if let Some(tabs) = window.downcast::<EditorTabs>()
                        && !candidates.contains(&tabs)
                    {
                        candidates.push(tabs);
                    }
                }
                for tabs_handle in candidates {
                    let opened = tabs_handle
                        .update(cx, |tabs, window, cx| {
                            tabs.open_path_in_tab(path.clone(), window, cx);
                            window.activate_window();
                        })
                        .is_ok();
                    if opened {
                        record_recent_file_and_refresh(&path, cx);
                        return;
                    }
                }
            }
            if try_load_into_active_blank_window(cx, &path) {
                return;
            }
            if let Err(err) = open_file_in_new_window(cx, &path) {
                let i18n = cx.global::<I18nManager>().snapshot();
                let title = i18n.t("message_open_failed", &[]);
                let detail = read_error_detail(&err, &path, &i18n);
                show_window_prompt(error_window, &title, &detail, cx);
            }
        });
    })
    .detach();
}

/// 记录最近文件并刷新菜单与窗口。
pub(crate) fn record_recent_file_and_refresh(path: &Path, cx: &mut App) {
    if record_recent_file(path).is_err() {
        return;
    }
    install_menus(cx);
    cx.refresh_windows();
}

/// 清空最近文件历史并刷新菜单与窗口。
fn clear_recent_files_and_refresh(cx: &mut App) {
    if clear_recent_files().is_err() {
        return;
    }
    install_menus(cx);
    cx.refresh_windows();
}

#[cfg(target_os = "macos")]
/// 检查 `/usr/local/bin/rumark` 是否正确指向当前应用。
///
/// 仅当该符号链接存在**且**（直接或经一层规范化后）解析到
/// 当前正在运行的可执行文件时返回 `true`。
fn is_cli_symlink_current_app() -> bool {
    let link = std::path::Path::new("/usr/local/bin/rumark");
    let Ok(target) = std::fs::read_link(link) else {
        return false; // 不存在或不是符号链接
    };
    let resolved = if target.is_absolute() {
        // 规范化目标本身（悬空时可能失败）。
        std::fs::canonicalize(&target).unwrap_or(target)
    } else {
        // 相对路径——从符号链接所在父目录解析。
        link.parent()
            .unwrap_or(std::path::Path::new("/"))
            .join(&target)
            .canonicalize()
            .unwrap_or(target)
    };
    match std::env::current_exe() {
        Ok(exe) => resolved == exe,
        Err(_) => false,
    }
}

#[cfg(any(target_os = "macos", test))]
/// 将路径转义为 AppleScript 字符串字面量。
fn applescript_string_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

#[cfg(any(target_os = "macos", test))]
/// 安装成功提示正文：带上链接位置与终端用法示例。
fn cli_installed_detail(i18n: &I18nSnapshot, bin_link: &str) -> String {
    i18n.t("message_cli_installed_detail", &[("location", bin_link)])
}

#[cfg(any(target_os = "macos", test))]
/// 安装失败提示正文：用户在管理员密码框点了取消，与真实失败分开表述。
fn cli_install_failure_detail(i18n: &I18nSnapshot, stderr: &str) -> String {
    if stderr.contains("User canceled") || stderr.contains("(-128)") {
        i18n.t("message_cli_install_cancelled", &[])
    } else {
        i18n.t("message_cli_install_failed", &[("error", stderr)])
    }
}

#[cfg(any(target_os = "macos", test))]
/// 卸载失败提示正文：同样区分取消与失败。
fn cli_uninstall_failure_detail(i18n: &I18nSnapshot, stderr: &str) -> String {
    if stderr.contains("User canceled") || stderr.contains("(-128)") {
        i18n.t("message_cli_uninstall_cancelled", &[])
    } else {
        i18n.t("message_cli_uninstall_failed", &[("error", stderr)])
    }
}

#[cfg(target_os = "macos")]
/// 安装命令行工具符号链接。
pub(crate) fn install_cli_tool(cx: &mut App) {
    use std::process::Command;

    let bin_link = "/usr/local/bin/rumark";
    let i18n = cx.global::<I18nManager>().snapshot();

    let current_exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            let detail = i18n.t(
                "message_cli_exe_path_failed",
                &[("error", &err.to_string())],
            );
            show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
            return;
        }
    };

    // 仅允许来自便携式 .app 包（如拖入 /Applications 安装）的调用
    if !current_exe
        .to_string_lossy()
        .contains(".app/Contents/MacOS/")
    {
        let detail = i18n.t("message_cli_requires_bundle", &[]);
        show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
        return;
    }

    let exe_path = applescript_string_literal(&current_exe.to_string_lossy());
    let link_path = applescript_string_literal(bin_link);
    let script = format!(
        r#"set exePath to {exe_path}
set linkPath to {link_path}
do shell script "rm -f " & quoted form of linkPath & linefeed & "ln -s " & quoted form of exePath & space & quoted form of linkPath with administrator privileges"#
    );

    match Command::new("osascript").arg("-e").arg(&script).output() {
        Ok(output) => {
            if output.status.success() {
                let title = i18n.t("message_cli_installed_title", &[]);
                let detail = cli_installed_detail(&i18n, bin_link);
                show_window_prompt_with_level(
                    cx.active_window(),
                    PromptLevel::Info,
                    &title,
                    &detail,
                    cx,
                );
            } else {
                // 用户在管理员密码框点了取消，或链接创建因其他原因失败。
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let detail = cli_install_failure_detail(&i18n, &stderr);
                show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
            }
        }
        Err(err) => {
            let detail = i18n.t(
                "message_cli_installer_run_failed",
                &[("error", &err.to_string())],
            );
            show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
        }
    }
    // 刷新菜单，使安装/卸载标签随之切换。
    install_menus(cx);
}

#[cfg(target_os = "macos")]
/// 卸载命令行工具符号链接。
pub(crate) fn uninstall_cli_tool(cx: &mut App) {
    use std::process::Command;

    let bin_link = "/usr/local/bin/rumark";
    let i18n = cx.global::<I18nManager>().snapshot();

    if !is_cli_symlink_current_app() {
        let detail = i18n.t("message_cli_not_installed", &[]);
        show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
        return;
    }

    let link_path = applescript_string_literal(bin_link);
    let script = format!(
        r#"set linkPath to {link_path}
do shell script "rm -f " & quoted form of linkPath with administrator privileges"#
    );

    match Command::new("osascript").arg("-e").arg(&script).output() {
        Ok(output) => {
            if output.status.success() {
                let title = i18n.t("message_cli_uninstalled_title", &[]);
                let detail = i18n.t("message_cli_uninstalled_detail", &[]);
                show_window_prompt_with_level(
                    cx.active_window(),
                    PromptLevel::Info,
                    &title,
                    &detail,
                    cx,
                );
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let detail = cli_uninstall_failure_detail(&i18n, &stderr);
                show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
            }
        }
        Err(err) => {
            let detail = i18n.t(
                "message_cli_uninstaller_run_failed",
                &[("error", &err.to_string())],
            );
            show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
        }
    }
    // 刷新菜单，使安装/卸载标签随之切换。
    install_menus(cx);
}

#[cfg(not(target_os = "macos"))]
/// 安装命令行工具（非 macOS 下仅提示不支持）。
pub(crate) fn install_cli_tool(cx: &mut App) {
    let detail = cx
        .global::<I18nManager>()
        .snapshot()
        .t("message_cli_install_macos_only", &[]);
    show_install_cli_error(cx, "message_cli_install_failed_title", &detail);
}

#[cfg(not(target_os = "macos"))]
/// 卸载命令行工具（非 macOS 下仅提示不支持）。
pub(crate) fn uninstall_cli_tool(cx: &mut App) {
    let detail = cx
        .global::<I18nManager>()
        .snapshot()
        .t("message_cli_uninstall_macos_only", &[]);
    show_install_cli_error(cx, "message_cli_uninstall_failed_title", &detail);
}

/// 显示命令行工具安装失败提示。
///
/// 标题按当前语言取键值，正文由调用方生成（可能是本地化的，也可能是系统错误原文）。
fn show_install_cli_error(cx: &mut App, title_key: &str, detail: &str) {
    let title = cx.global::<I18nManager>().snapshot().t(title_key, &[]);
    show_window_prompt_with_level(
        cx.active_window(),
        PromptLevel::Critical,
        &title,
        detail,
        cx,
    );
}

/// 从编辑器侧记录最近文件。
pub(crate) fn record_recent_file_from_editor(path: &Path, cx: &mut App) {
    record_recent_file_and_refresh(path, cx);
}

/// 在指定窗口弹出提示框；无窗口时输出到标准错误。
///
/// 动作分发期间活动窗口被占用，同步 `update` 必失败，故统一经 `spawn`
/// 延后到下一次循环执行（与 `with_active_editor` 同款处理）。对话框级别
/// 可指定，便于信息类对话框复用。
fn show_window_prompt_with_level(
    window: Option<AnyWindowHandle>,
    level: PromptLevel,
    title: &str,
    detail: &str,
    cx: &mut App,
) {
    let Some(window) = window else {
        return;
    };
    let ok = cx.global::<I18nManager>().snapshot().t("dialog_ok", &[]);
    let title = title.to_string();
    let detail = detail.to_string();
    cx.spawn(async move |cx| {
        let _ = window.update(cx, |_view, window, cx| {
            // 对话框 future 必须轮询才会弹出：转交后台任务等待用户响应。
            let buttons = [ok.as_str()];
            let prompt = window.prompt(level, &title, Some(&detail), &buttons, cx);
            cx.spawn(async move |_| {
                let _ = prompt.await;
            })
            .detach();
        });
    })
    .detach();
}

/// 在指定窗口显示错误提示，无窗口时输出到标准错误。
fn show_window_prompt(window: Option<AnyWindowHandle>, title: &str, detail: &str, cx: &mut App) {
    show_window_prompt_with_level(window, PromptLevel::Critical, title, detail, cx);
}

/// Android 单窗口下取唯一编辑器窗口（取最新一个，正常最多只有一个）。
#[cfg(target_os = "android")]
fn single_editor_window(cx: &App) -> Option<WindowHandle<Editor>> {
    cx.windows()
        .into_iter()
        .rev()
        .find_map(|window| window.downcast::<Editor>())
}

/// Android 单窗语义下 `active_window()` 恒为 None，从已开窗口里找编辑器根视图。
fn fallback_editor_window(cx: &App) -> Option<AnyWindowHandle> {
    #[cfg(target_os = "android")]
    {
        single_editor_window(cx).map(|handle| handle.into())
    }
    #[cfg(not(target_os = "android"))]
    {
        cx.windows()
            .into_iter()
            .rev()
            .find(|window| is_editor_root_window(*window))
    }
}

/// 对当前活动编辑器执行一次更新操作。
///
/// 桌面多标签窗口自动定位到当前激活的子标签编辑器；调用方处于动作分发中时经
/// `spawn` 延后更新（避免窗口正被 take 导致同步 `update` 失败）。
fn with_active_editor(
    cx: &mut App,
    update: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>) + 'static,
) {
    // Android 平台 `active_window()` 恒为 None（单窗语义由应用上下文跟踪），
    // 必须回退到已打开的编辑器窗口，否则另存为/导出/关于等菜单动作全部静默失效。
    let window = cx.active_window().or_else(|| fallback_editor_window(cx));
    let Some(window) = window
        .filter(|window| is_editor_root_window(*window))
        .or_else(|| fallback_editor_window(cx))
    else {
        return;
    };
    let handle = EditorHandle::from_any(window);
    cx.spawn(async move |cx| {
        let _ = handle.update(cx, |editor, window, cx| update(editor, window, cx));
    })
    .detach();
}

/// 在当前活动编辑器上打开关于对话框（框架 `Dialog`）。
fn show_about_dialog_on_active_editor(cx: &mut App) {
    with_active_editor(cx, move |editor, window, cx| {
        editor.open_about_dialog(window, cx);
    });
}

/// 在当前活动编辑器上手动触发检查更新。
fn check_updates_on_active_editor(cx: &mut App) {
    with_active_editor(cx, move |editor, window, cx| {
        editor.check_for_updates(window, cx);
    });
}

/// 读取供菜单展示的最近文件列表。
fn recent_files_for_menu() -> Vec<PathBuf> {
    read_recent_files().unwrap_or_default()
}

/// 最近文件菜单项的最大标签字符数（按 Unicode 标量计）；超长路径的中间部分用省略号代替。
const RECENT_MENU_LABEL_MAX_CHARS: usize = 48;

/// 缩短最近文件菜单标签：优先保留文件名与末尾目录，前面加省略号。
///
/// 完整路径仍保存在 `OpenRecentFile` 动作里（打开文件不受影响），这里只压缩
/// 显示文本，避免长路径撑满菜单。短路径原样返回。
fn shorten_recent_menu_label(path: &Path) -> String {
    let full = path.to_string_lossy();
    if full.chars().count() <= RECENT_MENU_LABEL_MAX_CHARS {
        return full.into_owned();
    }
    // 从尾部按字符截取，尽量保住文件名与直接父目录。
    let keep = RECENT_MENU_LABEL_MAX_CHARS.saturating_sub(1);
    let tail: String = full
        .chars()
        .rev()
        .take(keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

/// 打开最近文件（错误提示定位到当前活动窗口）。
fn open_recent_file(cx: &mut App, path: PathBuf) {
    let error_window = cx.active_window();
    open_recent_file_with_error_window(cx, path, error_window);
}

/// 打开最近文件并把错误提示定位到指定窗口。
fn open_recent_file_with_error_window(
    cx: &mut App,
    path: PathBuf,
    error_window: Option<AnyWindowHandle>,
) {
    if !path.is_file() {
        let _ = remove_recent_file(&path);
        install_menus(cx);
        cx.refresh_windows();
        let detail = cx.global::<I18nManager>().snapshot().t(
            "message_recent_missing_message",
            &[("path", &path.to_string_lossy())],
        );
        let title = cx
            .global::<I18nManager>()
            .snapshot()
            .t("message_recent_missing_title", &[]);
        show_window_prompt(error_window, &title, &detail, cx);
        return;
    }

    open_file_preferring_blank_window(cx, path, error_window);
}

/// 收集关闭与退出时需依次确认的窗口候选。
fn current_window_candidates(cx: &mut App) -> Vec<AnyWindowHandle> {
    let mut candidates = Vec::new();
    let mut push_unique = |window: AnyWindowHandle| {
        if candidates
            .iter()
            .all(|candidate: &AnyWindowHandle| candidate.window_id() != window.window_id())
        {
            candidates.push(window);
        }
    };

    if let Some(window) = cx.active_window() {
        push_unique(window);
    }
    if let Some(windows) = cx.window_stack() {
        for window in windows {
            push_unique(window);
        }
    }
    for window in cx.windows() {
        push_unique(window);
    }

    candidates
}

/// 返回编辑器窗口数及单窗口当前文档路径（不计偏好设置等辅助窗口）。
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) fn editor_update_restart_context(
    cx: &mut App,
    current_window: AnyWindowHandle,
) -> (usize, Option<PathBuf>) {
    let mut candidates = current_window_candidates(cx);
    if candidates
        .iter()
        .all(|candidate| candidate.window_id() != current_window.window_id())
    {
        candidates.push(current_window);
    }
    let editors: Vec<AnyWindowHandle> = candidates
        .into_iter()
        .filter(|window| is_editor_root_window(*window))
        .collect();
    let count = editors.len();
    let file_path = if count == 1 {
        active_editor_entity_in_window(editors[0], cx).and_then(|editor| {
            editor.read_with(cx, |editor, _| editor.update_restart_document_path())
        })
    } else {
        None
    };
    (count, file_path)
}

/// 请求关闭指定编辑器窗口（多标签下为关闭当前标签，含未保存确认；最后一标签关闭才关窗）。
///
/// 泛化到任意 `AppContext`，以便既能在同步路径调用，也能在 `spawn` 出
/// 的异步任务（`AsyncApp`）中调用。
fn request_close_editor_window(window: AnyWindowHandle, cx: &mut impl AppContext) -> bool {
    #[cfg(not(target_os = "android"))]
    if let Some(tabs) = window.downcast::<EditorTabs>() {
        return tabs
            .update(cx, |tabs, window, cx| {
                tabs.request_close_active_tab(window, cx);
            })
            .is_ok();
    }
    let Some(window) = window.downcast::<Editor>() else {
        return false;
    };

    window
        .update(cx, |editor, window, cx| {
            editor.request_close_current_window(window, cx);
        })
        .is_ok()
}

/// 结束应用界面：Android 走 Java `finishAndRemoveTask` 让系统销毁 Activity，
/// 由事件循环收到 `Destroy` 后自然退出；其它平台沿用 `cx.quit()`。
///
/// Android 上不能在 `App` 可变借用期间直接 `cx.quit()`：平台层的退出回调
/// 会同步执行 `App::shutdown` 并再次 `borrow_mut()`，触发 RefCell 重入 panic。
pub(crate) fn quit_application(cx: &mut App) {
    #[cfg(target_os = "android")]
    if finish_android_activity() {
        return;
    }
    cx.quit();
}

/// 调 Java `RgpuiInputActivity.exitApp()` 结束当前任务与 Activity。
#[cfg(target_os = "android")]
fn finish_android_activity() -> bool {
    use jni::{jni_sig, jni_str};

    let result = rgpui_android::bridge::with_env(|env| {
        let activity = rgpui_android::bridge::activity(env)?;
        env.call_method(&activity, jni_str!("exitApp"), jni_sig!("()V"), &[])
            .map_err(|err| format!("调用 exitApp 失败：{err}"))?;
        Ok(())
    });
    match result {
        Ok(()) => true,
        Err(err) => {
            log::error!("rumark: 结束 Android Activity 失败：{err}");
            false
        }
    }
}

/// 请求关闭当前编辑器窗口。
fn request_close_current_editor_window(cx: &mut App) {
    let candidates = current_window_candidates(cx);
    if candidates.is_empty() {
        quit_application(cx);
        return;
    }

    // 本函数由动作分发触发（原生菜单经 `App::dispatch_action` 先 take 活动窗口，
    // 键盘快捷键则在窗口 `update` 内），同步对活动窗口 `update` 必失败
    // （与 F12 同款的教训）。故经 `spawn` 延后到下一次循环，此时窗口已归位；
    // 多窗口下依次尝试，首个成功者即当前活动窗口。
    cx.spawn(async move |cx| {
        for window in candidates {
            if request_close_editor_window(window, cx) {
                return;
            }
        }
    })
    .detach();
}

/// 逐窗确认后请求退出应用。
pub(crate) fn request_quit_application(cx: &mut App) {
    cx.set_global(PendingApplicationQuit(true));
    cx.spawn(async move |cx| {
        cx.update(continue_pending_application_quit);
    })
    .detach();
}

/// 继续关闭其余窗口（多标签下逐个确认各窗口的脏标签）；保存或放弃后会再次调用。
fn continue_pending_application_quit(cx: &mut App) {
    if !cx.has_global::<PendingApplicationQuit>() || !cx.global::<PendingApplicationQuit>().0 {
        return;
    }

    for window in current_window_candidates(cx) {
        #[cfg(not(target_os = "android"))]
        if let Some(tabs) = window.downcast::<EditorTabs>() {
            let should_close = tabs
                .update(cx, |tabs, window, cx| {
                    tabs.on_window_should_close(window, cx)
                })
                .unwrap_or(false);
            if !should_close {
                return;
            }
            continue;
        }
        let Some(window) = window.downcast::<Editor>() else {
            continue;
        };

        let should_close = window
            .update(cx, |editor, window, cx| {
                editor.on_window_should_close(window, cx)
            })
            .unwrap_or(false);
        if !should_close {
            return;
        }
    }

    cx.update_global::<PendingApplicationQuit, _>(|pending, _cx| pending.0 = false);
    quit_application(cx);
}

/// 窗口保存或放弃后继续退出请求。
pub(crate) fn resume_pending_application_quit(cx: &mut Context<Editor>) {
    cx.spawn(async move |_this, cx| {
        cx.update(continue_pending_application_quit);
    })
    .detach();
}

/// 从应用级保存回调恢复退出请求（桌面多标签移除标签时调用）。
#[cfg(not(target_os = "android"))]
pub(crate) fn resume_pending_application_quit_app(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(continue_pending_application_quit);
    })
    .detach();
}

/// 用户取消未保存对话框时中止整应用退出请求。
pub(crate) fn cancel_pending_application_quit(cx: &mut Context<Editor>) {
    if cx.has_global::<PendingApplicationQuit>() {
        cx.update_global::<PendingApplicationQuit, _>(|pending, _cx| pending.0 = false);
    }
}

/// 仅供测试初始化退出请求 global：生产路径由 `init` 注册，但测试只需这一个 global，
/// 不能调用 `init`（它会装窗口关闭订阅，最后一窗关闭即退出应用，破坏测试进程）。
#[cfg(test)]
pub(crate) fn init_pending_application_quit_for_test(cx: &mut App) {
    cx.set_global(PendingApplicationQuit::default());
}

/// 按当前应用状态执行应用菜单动作。
pub(crate) fn dispatch_menu_action(action: &dyn Action, cx: &mut App) {
    if action.as_any().is::<NewDocument>() {
        // 桌面端在当前编辑器窗口新建空白标签（无编辑器窗口时开新窗）；Android 单窗口清空重建。
        if cfg!(target_os = "android") {
            with_active_editor(cx, |editor, window, cx| {
                editor.request_new_document(window, cx)
            });
        } else {
            #[cfg(not(target_os = "android"))]
            request_new_blank_tab(cx);
        }
    } else if action.as_any().is::<SelectNextTab>() {
        #[cfg(not(target_os = "android"))]
        request_select_adjacent_tab(cx, true);
    } else if action.as_any().is::<SelectPreviousTab>() {
        #[cfg(not(target_os = "android"))]
        request_select_adjacent_tab(cx, false);
    } else if action.as_any().is::<SplitTabToNewWindow>() {
        #[cfg(not(target_os = "android"))]
        request_split_active_tab(cx);
    } else if let Some(action) = action.as_any().downcast_ref::<MergeWindowInto>() {
        #[cfg(not(target_os = "android"))]
        request_merge_active_window(cx, action.target_window_id);
        #[cfg(target_os = "android")]
        let _ = action;
    } else if action.as_any().is::<NewWindow>() {
        // TUI 终端只有一个原生窗口：新建窗口退化为当前窗口新建（多标签时开新标签，
        // 否则走当前编辑器的新建流程，脏文档会先弹保存确认），避免顶掉当前窗口丢内容。
        #[cfg(all(feature = "tui", not(target_os = "android")))]
        request_new_blank_tab(cx);
        #[cfg(not(all(feature = "tui", not(target_os = "android"))))]
        open_editor_window(cx, String::new(), None);
    } else if action.as_any().is::<OpenFile>() {
        prompt_and_open_files(cx);
    } else if action.as_any().is::<OpenFolder>() {
        prompt_and_open_folder(cx);
    } else if action.as_any().is::<ImportHtml>() {
        prompt_and_import_html(cx);
    } else if action.as_any().is::<ImportDocx>() {
        prompt_and_import_docx(cx);
    } else if action.as_any().is::<OpenPreferences>() {
        // TUI 不提供偏好设置入口：语言、主题已有独立菜单，无需重复的偏好浮层。
        #[cfg(not(feature = "tui"))]
        open_preferences_window(cx);
    } else if let Some(action) = action.as_any().downcast_ref::<OpenRecentFile>() {
        open_recent_file(cx, PathBuf::from(&action.path));
    } else if action.as_any().is::<NoRecentFiles>() {
    } else if action.as_any().is::<ClearRecentFiles>() {
        clear_recent_files_and_refresh(cx);
    } else if action.as_any().is::<AddLanguageConfig>() {
        prompt_and_import_language_config(cx);
    } else if action.as_any().is::<AddThemeConfig>() {
        prompt_and_import_theme_config(cx);
    } else if action.as_any().is::<SaveDocument>() {
        with_active_editor(cx, |editor, window, cx| editor.save_document(window, cx));
    } else if action.as_any().is::<SaveDocumentAs>() {
        with_active_editor(cx, |editor, window, cx| editor.save_document_as(window, cx));
    } else if action.as_any().is::<ExportHtml>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.export_document_as_html(window, cx)
        });
    } else if action.as_any().is::<CopyRichGeneric>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.copy_rich_html_to_clipboard(
                crate::export::rich_text::RichPlatform::Generic,
                window,
                cx,
            )
        });
    } else if action.as_any().is::<CopyRichWechat>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.copy_rich_html_to_clipboard(
                crate::export::rich_text::RichPlatform::Wechat,
                window,
                cx,
            )
        });
    } else if action.as_any().is::<CopyRichZhihu>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.copy_rich_html_to_clipboard(
                crate::export::rich_text::RichPlatform::Zhihu,
                window,
                cx,
            )
        });
    } else if action.as_any().is::<CopyRichToutiao>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.copy_rich_html_to_clipboard(
                crate::export::rich_text::RichPlatform::Toutiao,
                window,
                cx,
            )
        });
    } else if action.as_any().is::<ExportPdf>() {
        #[cfg(feature = "export-pdf")]
        with_active_editor(cx, |editor, window, cx| {
            editor.export_document_with_format(crate::export::ExportFormat::Pdf, window, cx)
        });
    } else if action.as_any().is::<ExportDocx>() {
        #[cfg(feature = "export-docx")]
        with_active_editor(cx, |editor, window, cx| {
            editor.export_document_with_format(crate::export::ExportFormat::Docx, window, cx)
        });
    } else if action.as_any().is::<ExportEpub>() {
        #[cfg(feature = "export-epub")]
        with_active_editor(cx, |editor, window, cx| {
            editor.export_document_with_format(crate::export::ExportFormat::Epub, window, cx)
        });
    } else if action.as_any().is::<ShowVersionHistory>() {
        with_active_editor(cx, |editor, _window, cx| editor.open_version_history(cx));
    } else if action.as_any().is::<ShowAttachments>() {
        with_active_editor(cx, |editor, window, cx| editor.open_attachments(window, cx));
    } else if let Some(action) = action.as_any().downcast_ref::<SelectTheme>() {
        match apply_configured_theme(cx, &action.theme_id) {
            Ok(changed) => {
                if changed {
                    install_menus(cx);
                    cx.refresh_windows();
                }
            }
            Err(err) => {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_save_preferences_failed", &[]);
                show_window_prompt(cx.active_window(), &title, &err.to_string(), cx);
            }
        }
    } else if let Some(action) = action.as_any().downcast_ref::<SelectLanguage>() {
        match apply_configured_language(cx, &action.language_id) {
            Ok(changed) => {
                if changed {
                    install_menus(cx);
                    cx.refresh_windows();
                }
            }
            Err(err) => {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_save_preferences_failed", &[]);
                show_window_prompt(cx.active_window(), &title, &err.to_string(), cx);
            }
        }
    } else if action.as_any().is::<ShowAbout>() {
        show_about_dialog_on_active_editor(cx);
    } else if action.as_any().is::<CheckForUpdates>() {
        check_updates_on_active_editor(cx);
    } else if action.as_any().is::<InstallCliTool>() {
        install_cli_tool(cx);
    } else if action.as_any().is::<UninstallCliTool>() {
        uninstall_cli_tool(cx);
    } else if action.as_any().is::<ToggleWorkspace>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.toggle_workspace_drawer(window, cx);
        });
    } else if action.as_any().is::<ToggleMultiTabMode>() {
        let enabled = !crate::config::EditorSettings::multi_tab_enabled(cx);
        crate::config::EditorSettings::set_multi_tab_enabled(cx, enabled);
        sync_global_settings_menu_state(cx);
    } else if action.as_any().is::<ToggleSnapshotRecording>() {
        let enabled = !crate::config::EditorSettings::snapshot_recording_enabled(cx);
        crate::config::EditorSettings::set_snapshot_enabled(cx, enabled);
        sync_global_settings_menu_state(cx);
    } else if action.as_any().is::<ToggleViewMode>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.on_toggle_view_mode_action(&ToggleViewMode, window, cx);
        });
    } else if action.as_any().is::<ToggleFocusMode>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.on_toggle_focus_mode(&ToggleFocusMode, window, cx);
        });
    } else if action.as_any().is::<ToggleTypewriterMode>() {
        with_active_editor(cx, |editor, window, cx| {
            editor.on_toggle_typewriter_mode(&ToggleTypewriterMode, window, cx);
        });
    } else if action.as_any().is::<QuitApplication>() {
        request_quit_application(cx);
    } else if action.as_any().is::<CloseWindow>() {
        request_close_current_editor_window(cx);
    }
}

/// 主题菜单一级菜单保留的常用主题（顺序即展示顺序）；其余主题收进「更多主题」子菜单。
const COMMON_THEME_IDS: &[&str] = &[
    crate::theme::THEME_ID_DARK,
    crate::theme::THEME_ID_LIGHT,
    "Catppuccin Latte",
    "Catppuccin Mocha",
    "Tokyo Night",
    "Gruvbox Dark",
    "Solarized Light",
    "Solarized Dark",
];

/// 构造「视图」菜单项：按当前状态勾选开关项，已开启的专注 / 打字机模式
/// 文案改为「退出…」，让用户一眼看出怎样回到正常模式。
#[cfg_attr(target_os = "android", allow(unused_variables))]
pub(crate) fn build_view_items(
    i18n: &crate::i18n::I18nSnapshot,
    state: ViewMenuState,
    multi_tab_enabled: bool,
    snapshot_enabled: bool,
    #[allow(unused_variables)] merge_targets: &[(u64, String)],
) -> Vec<MenuItem> {
    let focus_label = if state.focus_mode {
        i18n.t("menu_exit_focus_mode", &[])
    } else {
        i18n.t("keys_toggle_focus_mode", &[])
    };
    let typewriter_label = if state.typewriter_mode {
        i18n.t("menu_exit_typewriter_mode", &[])
    } else {
        i18n.t("keys_toggle_typewriter_mode", &[])
    };
    let mut items = vec![
        MenuItem::action(i18n.t("keys_toggle_view_mode", &[]), ToggleViewMode)
            .checked(state.source_view),
        MenuItem::action(i18n.t("keys_toggle_workspace", &[]), ToggleWorkspace)
            .checked(state.workspace_open),
    ];
    // Android 单窗口且没有快照侧栏，这两个开关在移动端点了没有可见效果。
    #[cfg(not(target_os = "android"))]
    {
        items.push(
            MenuItem::action(i18n.t("menu_view_multi_tab", &[]), ToggleMultiTabMode)
                .checked(multi_tab_enabled),
        );
        items.push(
            MenuItem::action(i18n.t("menu_view_snapshots", &[]), ToggleSnapshotRecording)
                .checked(snapshot_enabled),
        );
        items.push(MenuItem::separator());
        if multi_tab_enabled {
            items.push(MenuItem::action(
                i18n.t("menu_view_split_tab", &[]),
                SplitTabToNewWindow,
            ));
            let merge_items = if merge_targets.is_empty() {
                vec![
                    MenuItem::action(i18n.t("menu_view_merge_no_target", &[]), NoRecentFiles)
                        .disabled(true),
                ]
            } else {
                merge_targets
                    .iter()
                    .map(|(id, name)| {
                        MenuItem::action(
                            name.clone(),
                            MergeWindowInto {
                                target_window_id: *id,
                            },
                        )
                    })
                    .collect()
            };
            items.push(MenuItem::submenu(Menu {
                disabled: false,
                name: i18n.t("menu_view_merge_window", &[]).into(),
                items: merge_items,
            }));
            items.push(MenuItem::separator());
        }
    }
    items.push(MenuItem::action(focus_label, ToggleFocusMode).checked(state.focus_mode));
    items.push(
        MenuItem::action(typewriter_label, ToggleTypewriterMode).checked(state.typewriter_mode),
    );
    items
}

/// 按主题、语言与最近文件构造全部菜单（视图菜单使用默认未勾选状态，测试用）。
#[cfg(test)]
fn build_menus(
    active_theme_id: &str,
    theme_entries: &[crate::theme::ThemeCatalogEntry],
    i18n_manager: &I18nManager,
    recent_files: &[PathBuf],
) -> Vec<Menu> {
    build_menus_with_view_state(
        active_theme_id,
        theme_entries,
        i18n_manager,
        recent_files,
        ViewMenuState::default(),
    )
}

/// 按主题、语言、最近文件与当前视图状态构造全部菜单。
#[cfg(test)]
fn build_menus_with_view_state(
    active_theme_id: &str,
    theme_entries: &[crate::theme::ThemeCatalogEntry],
    i18n_manager: &I18nManager,
    recent_files: &[PathBuf],
    view_state: ViewMenuState,
) -> Vec<Menu> {
    build_menus_with_tab_setting(
        active_theme_id,
        theme_entries,
        i18n_manager,
        recent_files,
        view_state,
        true,
        &[],
    )
}

/// 一级「复制排版」菜单：把整篇文档排版为各平台富文本写入剪贴板。
/// 挂在标题栏顶层，省去「文件 → 导出 → 复制排版」的多级下钻。
fn copy_rich_top_menu(i18n_manager: &I18nManager) -> Menu {
    Menu {
        disabled: false,
        name: i18n_manager.t("menu_copy_rich", &[]).into(),
        items: vec![
            MenuItem::action(
                i18n_manager.t("menu_export_copy_rich_generic", &[]),
                CopyRichGeneric,
            ),
            MenuItem::action(
                i18n_manager.t("menu_export_copy_rich_wechat", &[]),
                CopyRichWechat,
            ),
            MenuItem::action(
                i18n_manager.t("menu_export_copy_rich_zhihu", &[]),
                CopyRichZhihu,
            ),
            MenuItem::action(
                i18n_manager.t("menu_export_copy_rich_toutiao", &[]),
                CopyRichToutiao,
            ),
        ],
    }
}

fn build_menus_with_tab_setting(
    active_theme_id: &str,
    theme_entries: &[crate::theme::ThemeCatalogEntry],
    i18n_manager: &I18nManager,
    recent_files: &[PathBuf],
    mut view_state: ViewMenuState,
    multi_tab_enabled: bool,
    merge_targets: &[(u64, String)],
) -> Vec<Menu> {
    // 菜单状态以运行中的应用设置为准，避免窗口视图状态副本覆盖全局开关。
    view_state.multi_tab_enabled = multi_tab_enabled;
    let theme_action = |entry: &crate::theme::ThemeCatalogEntry| -> MenuItem {
        let label = if entry.id.as_str() == active_theme_id {
            format!("\u{2713} {}", entry.name)
        } else {
            entry.name.to_string()
        };
        MenuItem::action(
            label,
            SelectTheme {
                theme_id: entry.id.to_string(),
            },
        )
    };
    // 常用主题放一级菜单，其余收进「更多主题」子菜单，避免主题菜单过长。
    let mut theme_items = COMMON_THEME_IDS
        .iter()
        .filter_map(|id| theme_entries.iter().find(|entry| entry.id == *id))
        .map(&theme_action)
        .collect::<Vec<_>>();
    let more_theme_items = theme_entries
        .iter()
        .filter(|entry| !COMMON_THEME_IDS.contains(&entry.id.as_str()))
        .map(&theme_action)
        .collect::<Vec<_>>();
    if !more_theme_items.is_empty() {
        theme_items.push(MenuItem::separator());
        theme_items.push(MenuItem::submenu(Menu {
            disabled: false,
            name: i18n_manager.t("menu_theme_more", &[]).into(),
            items: more_theme_items,
        }));
    }
    theme_items.push(MenuItem::separator());
    theme_items.push(MenuItem::action(
        i18n_manager.t("menu_theme_add_config", &[]),
        AddThemeConfig,
    ));

    let active_language_id = i18n_manager.active_language_id().to_string();
    let mut language_items = i18n_manager
        .listed_languages()
        .iter()
        .map(|entry| {
            let name = entry.name.to_string();
            let label = if entry.id.as_str() == active_language_id {
                format!("\u{2713} {name}")
            } else {
                name
            };
            MenuItem::action(
                label,
                SelectLanguage {
                    language_id: entry.id.to_string(),
                },
            )
        })
        .collect::<Vec<_>>();
    language_items.push(MenuItem::separator());
    language_items.push(MenuItem::action(
        i18n_manager.t("menu_language_add_config", &[]),
        AddLanguageConfig,
    ));

    let recent_items = if recent_files.is_empty() {
        vec![MenuItem::action(
            i18n_manager.t("menu_file_recent_empty", &[]),
            NoRecentFiles,
        )]
    } else {
        let mut items = recent_files
            .iter()
            .map(|path| {
                // 显示标签做省略以限制长度；动作里仍传完整路径，保证能打开。
                let label = shorten_recent_menu_label(path);
                let full_path = path.to_string_lossy().into_owned();
                MenuItem::action(label, OpenRecentFile { path: full_path })
            })
            .collect::<Vec<_>>();
        items.push(MenuItem::separator());
        items.push(MenuItem::action(
            i18n_manager.t("menu_file_recent_clear", &[]),
            ClearRecentFiles,
        ));
        items
    };

    #[cfg(target_os = "macos")]
    let initial_menus = {
        // macOS 下首个菜单为应用菜单（系统会用应用名覆盖标题），文件操作单独放在
        // “文件”菜单以符合 macOS 惯例。
        vec![
            Menu {
                disabled: false,
                name: i18n_manager.t("win_app_name", &[]).into(),
                items: vec![
                    #[cfg(not(feature = "tui"))]
                    MenuItem::action(
                        i18n_manager.t("menu_file_preferences", &[]),
                        OpenPreferences,
                    ),
                    #[cfg(not(feature = "tui"))]
                    MenuItem::separator(),
                    MenuItem::action(i18n_manager.t("menu_file_quit", &[]), QuitApplication),
                ],
            },
            Menu {
                disabled: false,
                name: i18n_manager.t("menu_file", &[]).into(),
                items: vec![
                    MenuItem::action(
                        i18n_manager.t(
                            if cfg!(target_os = "android") || !multi_tab_enabled {
                                "menu_file_new_document"
                            } else {
                                "menu_file_new_tab"
                            },
                            &[],
                        ),
                        NewDocument,
                    ),
                    MenuItem::action(i18n_manager.t("menu_file_new_window", &[]), NewWindow),
                    MenuItem::action(
                        i18n_manager.t(
                            if cfg!(target_os = "android") || !multi_tab_enabled {
                                "menu_file_close_window"
                            } else {
                                "menu_file_close_tab"
                            },
                            &[],
                        ),
                        CloseWindow,
                    ),
                    MenuItem::action(i18n_manager.t("menu_file_open", &[]), OpenFile),
                    MenuItem::action(i18n_manager.t("menu_file_open_folder", &[]), OpenFolder),
                    MenuItem::submenu(Menu {
                        disabled: false,
                        name: i18n_manager.t("menu_file_import", &[]).into(),
                        items: vec![
                            MenuItem::action(
                                i18n_manager.t("menu_file_import_html", &[]),
                                ImportHtml,
                            ),
                            MenuItem::action(
                                i18n_manager.t("menu_file_import_docx", &[]),
                                ImportDocx,
                            ),
                        ],
                    }),
                    MenuItem::submenu(Menu {
                        disabled: false,
                        name: i18n_manager.t("menu_file_recent", &[]).into(),
                        items: recent_items,
                    }),
                    MenuItem::separator(),
                    MenuItem::action(i18n_manager.t("menu_file_save", &[]), SaveDocument),
                    MenuItem::action(i18n_manager.t("menu_file_save_as", &[]), SaveDocumentAs),
                    MenuItem::submenu(Menu {
                        disabled: false,
                        name: i18n_manager.t("menu_export", &[]).into(),
                        items: vec![
                            MenuItem::action(i18n_manager.t("menu_export_html", &[]), ExportHtml),
                            #[cfg(feature = "export-pdf")]
                            MenuItem::action(i18n_manager.t("menu_export_pdf", &[]), ExportPdf),
                            #[cfg(feature = "export-docx")]
                            MenuItem::action(i18n_manager.t("menu_export_docx", &[]), ExportDocx),
                            #[cfg(feature = "export-epub")]
                            MenuItem::action(i18n_manager.t("menu_export_epub", &[]), ExportEpub),
                        ],
                    }),
                    #[cfg(not(target_os = "android"))]
                    MenuItem::separator(),
                    #[cfg(not(target_os = "android"))]
                    MenuItem::action(i18n_manager.t("menu_file_next_tab", &[]), SelectNextTab),
                    #[cfg(not(target_os = "android"))]
                    MenuItem::action(
                        i18n_manager.t("menu_file_previous_tab", &[]),
                        SelectPreviousTab,
                    ),
                ],
            },
        ]
    };

    #[cfg(not(target_os = "macos"))]
    let initial_menus = {
        vec![Menu {
            disabled: false,
            name: i18n_manager.t("menu_file", &[]).into(),
            items: vec![
                MenuItem::action(
                    i18n_manager.t(
                        if cfg!(target_os = "android") || !multi_tab_enabled {
                            "menu_file_new_document"
                        } else {
                            "menu_file_new_tab"
                        },
                        &[],
                    ),
                    NewDocument,
                ),
                MenuItem::action(i18n_manager.t("menu_file_new_window", &[]), NewWindow),
                MenuItem::action(
                    i18n_manager.t(
                        if cfg!(target_os = "android") || !multi_tab_enabled {
                            "menu_file_close_window"
                        } else {
                            "menu_file_close_tab"
                        },
                        &[],
                    ),
                    CloseWindow,
                ),
                MenuItem::action(i18n_manager.t("menu_file_open", &[]), OpenFile),
                MenuItem::action(i18n_manager.t("menu_file_open_folder", &[]), OpenFolder),
                MenuItem::submenu(Menu {
                    disabled: false,
                    name: i18n_manager.t("menu_file_import", &[]).into(),
                    items: vec![
                        MenuItem::action(i18n_manager.t("menu_file_import_html", &[]), ImportHtml),
                        MenuItem::action(i18n_manager.t("menu_file_import_docx", &[]), ImportDocx),
                    ],
                }),
                MenuItem::submenu(Menu {
                    disabled: false,
                    name: i18n_manager.t("menu_file_recent", &[]).into(),
                    items: recent_items,
                }),
                #[cfg(not(feature = "tui"))]
                MenuItem::action(
                    i18n_manager.t("menu_file_preferences", &[]),
                    OpenPreferences,
                ),
                MenuItem::separator(),
                MenuItem::action(i18n_manager.t("menu_file_save", &[]), SaveDocument),
                MenuItem::action(i18n_manager.t("menu_file_save_as", &[]), SaveDocumentAs),
                MenuItem::submenu(Menu {
                    disabled: false,
                    name: i18n_manager.t("menu_export", &[]).into(),
                    items: vec![
                        MenuItem::action(i18n_manager.t("menu_export_html", &[]), ExportHtml),
                        #[cfg(feature = "export-pdf")]
                        MenuItem::action(i18n_manager.t("menu_export_pdf", &[]), ExportPdf),
                        #[cfg(feature = "export-docx")]
                        MenuItem::action(i18n_manager.t("menu_export_docx", &[]), ExportDocx),
                        #[cfg(feature = "export-epub")]
                        MenuItem::action(i18n_manager.t("menu_export_epub", &[]), ExportEpub),
                    ],
                }),
                #[cfg(not(target_os = "android"))]
                MenuItem::separator(),
                #[cfg(not(target_os = "android"))]
                MenuItem::action(i18n_manager.t("menu_file_next_tab", &[]), SelectNextTab),
                #[cfg(not(target_os = "android"))]
                MenuItem::action(
                    i18n_manager.t("menu_file_previous_tab", &[]),
                    SelectPreviousTab,
                ),
                MenuItem::separator(),
                MenuItem::action(i18n_manager.t("menu_file_quit", &[]), QuitApplication),
            ],
        }]
    };

    #[cfg(target_os = "macos")]
    let help_items = {
        // 顺序：检查更新 / 分隔符 / 安装或卸载 CLI / 分隔符 / 关于。
        let mut items = vec![MenuItem::action(
            i18n_manager.t("menu_help_check_updates", &[]),
            CheckForUpdates,
        )];
        items.push(MenuItem::separator());
        // 按 CLI 是否已指向当前应用显示不同菜单项，仅便携式拖拽安装的 .app 需要；
        // 经安装包安装的应用由安装脚本维护符号链接。
        if is_cli_symlink_current_app() {
            items.push(MenuItem::action(
                i18n_manager.t("menu_help_uninstall_cli", &[]),
                UninstallCliTool,
            ));
        } else {
            items.push(MenuItem::action(
                i18n_manager.t("menu_help_install_cli", &[]),
                InstallCliTool,
            ));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::action(
            i18n_manager.t("menu_help_about", &[]),
            ShowAbout,
        ));
        items
    };
    #[cfg(not(target_os = "macos"))]
    let help_items = vec![
        MenuItem::action(
            i18n_manager.t("menu_help_check_updates", &[]),
            CheckForUpdates,
        ),
        MenuItem::action(i18n_manager.t("menu_help_about", &[]), ShowAbout),
    ];

    let view_items = build_view_items(
        &i18n_manager.snapshot(),
        view_state,
        multi_tab_enabled,
        view_state.snapshot_enabled,
        merge_targets,
    );

    let mut menus = initial_menus;
    if !multi_tab_enabled {
        for menu in &mut menus {
            if menu.name.as_ref() == i18n_manager.t("menu_file", &[]) {
                menu.items.retain(|item| {
                    !matches!(item, MenuItem::Action { action, .. }
                        if action.as_any().is::<SelectNextTab>()
                            || action.as_any().is::<SelectPreviousTab>())
                });
            }
        }
    }
    menus.extend([
        Menu {
            disabled: false,
            name: i18n_manager.t("menu_view", &[]).into(),
            items: view_items,
        },
        Menu {
            disabled: false,
            name: i18n_manager.t("menu_language", &[]).into(),
            items: language_items,
        },
        Menu {
            disabled: false,
            name: i18n_manager.t("menu_theme", &[]).into(),
            items: theme_items,
        },
        copy_rich_top_menu(i18n_manager),
        Menu {
            disabled: false,
            name: i18n_manager.t("menu_help", &[]).into(),
            items: help_items,
        },
    ]);
    menus
}

/// 安装原生菜单（Android 上改为登记到 `MobileMenus` 供自绘弹层使用）。
pub(crate) fn install_menus(cx: &mut App) {
    let recent_files = recent_files_for_menu();
    let theme_entries = crate::theme::available_theme_catalog(cx);
    let mut view_state = if cx.has_global::<ViewMenuState>() {
        *cx.global::<ViewMenuState>()
    } else {
        ViewMenuState::default()
    };
    view_state.multi_tab_enabled = crate::config::EditorSettings::multi_tab_enabled(cx);
    view_state.snapshot_enabled = crate::config::EditorSettings::snapshot_recording_enabled(cx);
    let menus = build_menus_with_tab_setting(
        &crate::theme::active_theme_id(cx),
        &theme_entries,
        cx.global::<I18nManager>(),
        &recent_files,
        view_state,
        crate::config::EditorSettings::multi_tab_enabled(cx),
        &merge_window_targets(cx),
    );
    #[cfg(target_os = "android")]
    {
        // Android 平台层不保存原生菜单，`set_menus` 之后 `get_menus()` 仍为 `None`；
        // 把同一份菜单转成可共享的 `OwnedMenu` 存进全局，并刷新窗口让自绘菜单生效。
        let owned = menus.into_iter().map(Menu::owned).collect::<Vec<_>>();
        cx.set_global(MobileMenus(owned));
        cx.refresh_windows();
    }
    #[cfg(not(target_os = "android"))]
    cx.set_menus(menus);
}

/// 弹出文件选择框并打开所选文件。
fn prompt_and_open_files(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_open_files_with_error_window(cx, error_window);
}

/// 弹出文件选择框并把错误提示定位到指定窗口。
fn prompt_and_open_files_with_error_window(cx: &mut App, error_window: Option<AnyWindowHandle>) {
    let prompt_title = cx.global::<I18nManager>().t("dialog_open_file_prompt", &[]);
    let prompt = crate::path_prompt::prompt_for_paths(
        cx,
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(prompt_title.into()),
        },
    );

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            cx.update(move |cx| {
                for path in paths {
                    open_file_preferring_blank_window(cx, path.into(), error_window);
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_open_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 弹出文件夹选择框，以所选文件夹为新窗口建立工作区。
///
/// 工作区遵循 IDE 语义：单个文件只是普通标签，只有显式「打开文件夹」才建立工作区。
pub(crate) fn prompt_and_open_folder(cx: &mut App) {
    let prompt_title = cx
        .global::<I18nManager>()
        .t("dialog_open_folder_prompt", &[]);
    let prompt = crate::path_prompt::prompt_for_paths(
        cx,
        PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt_title.into()),
        },
    );

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(mut paths))) => {
            if let Some(folder) = paths.drain(..).next() {
                cx.update(move |cx| {
                    open_workspace_window(cx, folder.into());
                });
            }
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_open_failed", &[]);
                show_window_prompt(cx.active_window(), &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 以指定文件夹为工作区根打开一个新窗口（仅桌面多标签形态建立工作区；
/// Android 单窗口沿用普通打开流程）。
#[cfg(not(target_os = "android"))]
pub(crate) fn open_workspace_window(cx: &mut App, folder: PathBuf) -> EditorHandle {
    if !folder.is_dir() {
        let title = cx
            .global::<I18nManager>()
            .snapshot()
            .t("message_open_failed", &[]);
        let detail = format!("{}", folder.display());
        show_window_prompt(cx.active_window(), &title, &detail, cx);
        return open_editor_window(cx, String::new(), None);
    }
    // 打开文件夹时复用当前未使用的空白窗口，避免新窗口压在空白页上。
    // 非空白窗口仍保留原文档，工作区在新窗口打开；TUI 单窗口下不另开窗口，
    // 直接在当前多标签窗口建立工作区，保留已有文档。
    if let Some(window) = cx
        .active_window()
        .and_then(|window| window.downcast::<EditorTabs>())
    {
        let reusable = window.read_with(cx, |tabs, cx| {
            (tabs.all_editor_entities().len() == 1)
                .then(|| tabs.active_editor_entity())
                .filter(|editor| editor.read_with(cx, |editor, cx| editor.is_blank_document(cx)))
        });
        if reusable.is_ok_and(|reusable| reusable.is_some()) || cfg!(feature = "tui") {
            let window_handle = AnyWindowHandle::from(window);
            let _ = window.update(cx, move |tabs, window, cx| {
                tabs.set_workspace_root(folder, window, cx);
            });
            return EditorHandle::from_any(window_handle);
        }
    }
    let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
    let handle = cx
        .open_window(rumark_window_options(bounds), move |window, cx| {
            let window_handle = window.window_handle();
            cx.new(move |cx| EditorTabs::new_with_workspace(window_handle, folder, cx))
        })
        .expect("newly opened workspace window should be created");
    handle
        .update(cx, |tabs, window, cx| {
            window.activate_window();
            tabs.force_install_close_guard(window, cx);
            let editor = tabs.active_editor_entity();
            editor.update(cx, |editor, cx| {
                show_pending_config_recovery(cx, window);
                crate::app_menu::sync_view_menu_state(cx, editor.view_menu_state());
                cx.notify();
            });
        })
        .expect("newly opened workspace window should be updateable");
    EditorHandle::from_any(handle.into())
}

#[cfg(target_os = "android")]
pub(crate) fn open_workspace_window(cx: &mut App, folder: PathBuf) -> EditorHandle {
    let _ = folder;
    open_editor_window(cx, String::new(), None)
}

/// 弹出文件选择框并导入所选 HTML 文件为 Markdown 文档。
fn prompt_and_import_html(cx: &mut App) {
    let error_window = cx.active_window();
    let prompt_title = cx
        .global::<I18nManager>()
        .t("dialog_import_html_prompt", &[]);
    let prompt = crate::path_prompt::prompt_for_paths(
        cx,
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(prompt_title.into()),
        },
    );

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            cx.update(move |cx| {
                for path in paths {
                    let path: PathBuf = path.into();
                    match read_markdown_file(&path)
                        .map(|html| crate::import::html_to_markdown(&html))
                    {
                        Ok(markdown) if markdown.trim().is_empty() => {
                            let i18n = cx.global::<I18nManager>().snapshot();
                            let title = i18n.t("message_import_failed", &[]);
                            let detail = format!(
                                "{}\n{}",
                                path.display(),
                                i18n.t("message_import_html_empty", &[])
                            );
                            show_window_prompt(error_window, &title, &detail, cx);
                        }
                        Ok(markdown) => open_imported_markdown(cx, markdown),
                        Err(err) => {
                            let i18n = cx.global::<I18nManager>().snapshot();
                            let title = i18n.t("message_import_failed", &[]);
                            let detail = format!("{}\n{err}", path.display());
                            show_window_prompt(error_window, &title, &detail, cx);
                        }
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_import_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 弹出文件选择框并导入所选 Word（.docx）文件为 Markdown 文档。
fn prompt_and_import_docx(cx: &mut App) {
    let error_window = cx.active_window();
    let prompt_title = cx
        .global::<I18nManager>()
        .t("dialog_import_docx_prompt", &[]);
    let prompt = crate::path_prompt::prompt_for_paths(
        cx,
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(prompt_title.into()),
        },
    );
    let executor = cx.background_executor().clone();

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            // 读取 ZIP、解析 XML 与内嵌图片编解码都在后台执行，避免阻塞界面。
            let results = executor
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let path: PathBuf = path.into();
                            let result = std::fs::read(&path)
                                .map_err(|err| err.to_string())
                                .and_then(|bytes| {
                                    crate::import::docx::docx_to_markdown(&bytes)
                                        .ok_or_else(String::new)
                                });
                            (path, result)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            cx.update(move |cx| {
                for (path, result) in results {
                    match result {
                        Ok(markdown) => open_imported_markdown(cx, markdown),
                        Err(detail) => {
                            let i18n = cx.global::<I18nManager>().snapshot();
                            let title = i18n.t("message_import_failed", &[]);
                            let detail = if detail.is_empty() {
                                format!(
                                    "{}\n{}",
                                    path.display(),
                                    i18n.t("message_import_docx_empty", &[])
                                )
                            } else {
                                format!("{}\n{detail}", path.display())
                            };
                            show_window_prompt(error_window, &title, &detail, cx);
                        }
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_import_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 桌面端在当前活动多标签窗口（若无则取最近的多标签窗口）新增一个空白标签。
#[cfg(not(target_os = "android"))]
fn request_new_blank_tab(cx: &mut App) {
    // 关闭多标签时「新建」等同开一个独立空白窗口。
    if !crate::config::EditorSettings::multi_tab_enabled(cx) {
        #[cfg(all(feature = "tui", not(target_os = "android")))]
        {
            // TUI 单窗口下不能再开第二个窗口（会顶掉当前窗口、内容无提示丢失），
            // 改为在当前编辑器内新建：脏文档先弹保存确认，干净/已确认后再清空。
            cx.spawn(async move |cx| {
                cx.update(|cx| {
                    let Some(window) = cx.active_window() else {
                        open_editor_window(cx, String::new(), None);
                        return;
                    };
                    let _ = window.update(cx, |root_view, window, app| {
                        if let Some(editor) = active_editor_entity_from_root(root_view, app) {
                            editor.update(app, |editor, cx| {
                                editor.request_new_document(window, cx);
                            });
                        }
                    });
                });
            })
            .detach();
            return;
        }
        #[cfg(not(all(feature = "tui", not(target_os = "android"))))]
        {
            open_editor_window(cx, String::new(), None);
            return;
        }
    }
    let target = cx
        .active_window()
        .and_then(|window| window.downcast::<EditorTabs>())
        .or_else(|| {
            cx.windows()
                .into_iter()
                .rev()
                .find_map(|window| window.downcast::<EditorTabs>())
        });
    let Some(tabs_handle) = target else {
        open_editor_window(cx, String::new(), None);
        return;
    };
    // 菜单动作分发期间窗口正被 take，延后到下一轮循环再改标签列表。
    cx.spawn(async move |cx| {
        let _ = tabs_handle.update(cx, |tabs, window, cx| {
            tabs.add_blank_tab(window, cx);
        });
    })
    .detach();
}

/// 桌面端切换当前多标签窗口的上一个/下一个标签。
#[cfg(not(target_os = "android"))]
#[cfg(not(target_os = "android"))]
fn active_tabs_window(cx: &App) -> Option<WindowHandle<EditorTabs>> {
    cx.active_window()
        .and_then(|window| window.downcast::<EditorTabs>())
        .or_else(|| {
            crate::editor::window_order::WindowActivationOrder::ordered(cx)
                .into_iter()
                .find_map(|window| window.downcast::<EditorTabs>())
        })
}

/// 列出可合并进的目标窗口（当前窗口除外），按最近激活顺序，以当前标签文件名标识。
#[cfg(not(target_os = "android"))]
pub(crate) fn merge_window_targets(cx: &App) -> Vec<(u64, String)> {
    let current = cx.active_window();
    let untitled = if cx.has_global::<I18nManager>() {
        cx.global::<I18nManager>()
            .t("mobile_untitled", &[])
            .to_string()
    } else {
        "Untitled".to_string()
    };
    let mut result = Vec::new();
    for window in crate::editor::window_order::WindowActivationOrder::ordered(cx) {
        if Some(window) == current {
            continue;
        }
        let Some(tabs) = window.downcast::<EditorTabs>() else {
            continue;
        };
        let label = tabs
            .read_with(cx, |tabs, app| {
                let editor = tabs.active_editor_entity();
                editor.read_with(app, |editor, _| {
                    editor
                        .document_path()
                        .and_then(|path| path.file_name())
                        .map(|name| name.to_string_lossy().into_owned())
                })
            })
            .unwrap_or_default()
            .unwrap_or_else(|| untitled.clone());
        result.push((window.window_id().as_u64(), label));
    }
    result
}

#[cfg(target_os = "android")]
pub(crate) fn merge_window_targets(_cx: &App) -> Vec<(u64, String)> {
    Vec::new()
}

#[cfg(not(target_os = "android"))]
fn request_select_adjacent_tab(cx: &mut App, next: bool) {
    let Some(tabs_handle) = active_tabs_window(cx) else {
        return;
    };
    cx.spawn(async move |cx| {
        let _ = tabs_handle.update(cx, move |tabs, window, cx| {
            if next {
                tabs.select_next_tab(window, cx);
            } else {
                tabs.select_previous_tab(window, cx);
            }
        });
    })
    .detach();
}

/// 把当前激活标签拆分为独立窗口。
#[cfg(not(target_os = "android"))]
fn request_split_active_tab(cx: &mut App) {
    let Some(tabs_handle) = active_tabs_window(cx) else {
        return;
    };
    cx.spawn(async move |cx| {
        let _ = tabs_handle.update(cx, move |tabs, window, cx| {
            let index = tabs.active_index();
            tabs.detach_tab_to_new_window(index, window, cx);
        });
    })
    .detach();
}

/// 把当前窗口的全部标签合并到指定窗口。
#[cfg(not(target_os = "android"))]
fn request_merge_active_window(cx: &mut App, target_window_id: u64) {
    let Some(source) = active_tabs_window(cx) else {
        return;
    };
    let target_id = WindowId::from(target_window_id);
    let target = crate::editor::window_order::WindowActivationOrder::ordered(cx)
        .into_iter()
        .find(|window| window.window_id() == target_id)
        .and_then(|window| window.downcast::<EditorTabs>());
    let Some(target) = target else {
        return;
    };
    cx.spawn(async move |cx| {
        let _ = source.update(cx, move |tabs, _window, cx| {
            tabs.merge_into_window(target, cx);
        });
    })
    .detach();
}

/// 打开导入得到的 Markdown：多标签下优先复用空白标签或新开标签，否则复用空白窗口/新建窗口。
pub(crate) fn open_imported_markdown(cx: &mut App, markdown: String) {
    #[cfg(not(target_os = "android"))]
    if let Some(tabs_handle) = cx
        .active_window()
        .and_then(|window| window.downcast::<EditorTabs>())
        && tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.open_imported_markdown(markdown.clone(), true, window, cx);
            })
            .is_ok()
    {
        return;
    }
    if let Some(window) = cx
        .active_window()
        .and_then(|window| window.downcast::<Editor>())
    {
        let blank = window
            .read_with(cx, |editor, cx| editor.is_blank_document(cx))
            .unwrap_or(false);
        if blank {
            let text = markdown.clone();
            let updated = window
                .update(cx, |editor, window, cx| {
                    editor.replace_document_from_markdown(text, None, cx);
                    editor.mark_dirty(cx);
                    window.activate_window();
                })
                .is_ok();
            if updated {
                return;
            }
        }
    }
    let handle = open_editor_window(cx, markdown, None);
    let _ = handle.update(cx, |editor, _window, cx| editor.mark_dirty(cx));
}

/// 弹出语言包选择框并导入所选配置。
fn prompt_and_import_language_config(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_import_language_config_with_error_window(cx, error_window);
}

/// 弹出语言包选择框并把错误定位到指定窗口。
fn prompt_and_import_language_config_with_error_window(
    cx: &mut App,
    error_window: Option<AnyWindowHandle>,
) {
    let prompt_title = cx
        .global::<I18nManager>()
        .t("dialog_add_language_prompt", &[]);
    let prompt = crate::path_prompt::prompt_for_paths(
        cx,
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt_title.into()),
        },
    );

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            cx.update(move |cx| {
                let result = import_language_config_and_select(cx, &path);
                match result {
                    Ok(_) => {
                        install_menus(cx);
                        cx.refresh_windows();
                    }
                    Err(err) => {
                        let title = cx
                            .global::<I18nManager>()
                            .t("message_config_import_failed", &[]);
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_config_import_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 弹出主题包选择框并导入所选配置。
fn prompt_and_import_theme_config(cx: &mut App) {
    let error_window = cx.active_window();
    prompt_and_import_theme_config_with_error_window(cx, error_window);
}

/// 弹出主题包选择框并把错误定位到指定窗口。
fn prompt_and_import_theme_config_with_error_window(
    cx: &mut App,
    error_window: Option<AnyWindowHandle>,
) {
    let prompt_title = cx.global::<I18nManager>().t("dialog_add_theme_prompt", &[]);
    let prompt = crate::path_prompt::prompt_for_paths(
        cx,
        PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt_title.into()),
        },
    );

    cx.spawn(async move |cx| match prompt.await {
        Ok(Ok(Some(paths))) => {
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            cx.update(move |cx| {
                let result = import_theme_config_and_select(cx, &path);
                match result {
                    Ok(_) => {
                        install_menus(cx);
                        cx.refresh_windows();
                    }
                    Err(err) => {
                        let title = cx
                            .global::<I18nManager>()
                            .t("message_config_import_failed", &[]);
                        show_window_prompt(error_window, &title, &err.to_string(), cx);
                    }
                }
            });
        }
        Ok(Err(err)) => {
            let detail = err.to_string();
            cx.update(move |cx| {
                let title = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("message_config_import_failed", &[]);
                show_window_prompt(error_window, &title, &detail, cx);
            });
        }
        Ok(Ok(None)) | Err(_) => {}
    })
    .detach();
}

/// 窗口全部关闭后退出应用。
fn handle_window_closed(cx: &mut App, _: WindowId) {
    if cx.windows().is_empty() {
        quit_application(cx);
    }
}

/// 安装菜单状态、动作处理与原生菜单栏。
pub(crate) fn init(cx: &mut App) {
    #[cfg(target_os = "android")]
    {
        // 最后一窗被移除时框架默认自动 `cx.quit()`，在 Android 会在窗口更新借用中
        // 重入 App::shutdown panic；关闭窗口后统一由 `handle_window_closed` 走
        // Java `finishAndRemoveTask` 结束 Activity，由 Destroy 事件让事件循环退出。
        cx.set_keep_alive_without_windows(true);
    }
    cx.set_global(MenuState::default());
    cx.set_global(PendingApplicationQuit::default());
    cx.set_global(ViewMenuState::default());
    let subscription = cx.on_window_closed(handle_window_closed);
    cx.global_mut::<MenuState>().window_closed_subscription = Some(subscription);

    cx.on_action(|_: &NewDocument, cx| {
        dispatch_menu_action(&NewDocument, cx);
    });
    cx.on_action(|_: &NewWindow, cx| {
        dispatch_menu_action(&NewWindow, cx);
    });
    #[cfg(not(target_os = "android"))]
    cx.on_action(|_: &SelectNextTab, cx| {
        dispatch_menu_action(&SelectNextTab, cx);
    });
    #[cfg(not(target_os = "android"))]
    cx.on_action(|_: &SelectPreviousTab, cx| {
        dispatch_menu_action(&SelectPreviousTab, cx);
    });
    cx.on_action(|_: &OpenFile, cx| {
        dispatch_menu_action(&OpenFile, cx);
    });
    cx.on_action(|_: &OpenFolder, cx| {
        dispatch_menu_action(&OpenFolder, cx);
    });
    cx.on_action(|_: &ImportHtml, cx| {
        dispatch_menu_action(&ImportHtml, cx);
    });
    cx.on_action(|_: &ImportDocx, cx| {
        dispatch_menu_action(&ImportDocx, cx);
    });
    cx.on_action(|_: &OpenPreferences, cx| {
        dispatch_menu_action(&OpenPreferences, cx);
    });
    cx.on_action(|action: &OpenRecentFile, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|_: &NoRecentFiles, cx| {
        dispatch_menu_action(&NoRecentFiles, cx);
    });
    cx.on_action(|_: &ClearRecentFiles, cx| {
        dispatch_menu_action(&ClearRecentFiles, cx);
    });
    cx.on_action(|_: &AddLanguageConfig, cx| {
        dispatch_menu_action(&AddLanguageConfig, cx);
    });
    cx.on_action(|_: &AddThemeConfig, cx| {
        dispatch_menu_action(&AddThemeConfig, cx);
    });
    cx.on_action(|_: &SaveDocument, cx| {
        dispatch_menu_action(&SaveDocument, cx);
    });
    cx.on_action(|_: &SaveDocumentAs, cx| {
        dispatch_menu_action(&SaveDocumentAs, cx);
    });
    cx.on_action(|_: &ExportHtml, cx| {
        dispatch_menu_action(&ExportHtml, cx);
    });
    cx.on_action(|_: &ExportPdf, cx| {
        dispatch_menu_action(&ExportPdf, cx);
    });
    cx.on_action(|_: &ExportDocx, cx| {
        dispatch_menu_action(&ExportDocx, cx);
    });
    cx.on_action(|_: &ExportEpub, cx| {
        dispatch_menu_action(&ExportEpub, cx);
    });
    cx.on_action(|_: &ShowVersionHistory, cx| {
        dispatch_menu_action(&ShowVersionHistory, cx);
    });
    cx.on_action(|_: &ShowAttachments, cx| {
        dispatch_menu_action(&ShowAttachments, cx);
    });
    cx.on_action(|_: &CopyRichGeneric, cx| {
        dispatch_menu_action(&CopyRichGeneric, cx);
    });
    cx.on_action(|_: &CopyRichWechat, cx| {
        dispatch_menu_action(&CopyRichWechat, cx);
    });
    cx.on_action(|_: &CopyRichZhihu, cx| {
        dispatch_menu_action(&CopyRichZhihu, cx);
    });
    cx.on_action(|_: &CopyRichToutiao, cx| {
        dispatch_menu_action(&CopyRichToutiao, cx);
    });
    cx.on_action(|action: &SelectTheme, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|action: &SelectLanguage, cx| {
        dispatch_menu_action(action, cx);
    });
    cx.on_action(|_: &ShowAbout, cx| {
        dispatch_menu_action(&ShowAbout, cx);
    });
    cx.on_action(|_: &CheckForUpdates, cx| {
        dispatch_menu_action(&CheckForUpdates, cx);
    });
    cx.on_action(|_: &ToggleWorkspace, cx| {
        dispatch_menu_action(&ToggleWorkspace, cx);
    });
    cx.on_action(|_: &ToggleMultiTabMode, cx| {
        dispatch_menu_action(&ToggleMultiTabMode, cx);
    });
    cx.on_action(|_: &ToggleSnapshotRecording, cx| {
        dispatch_menu_action(&ToggleSnapshotRecording, cx);
    });
    cx.on_action(|_: &ToggleViewMode, cx| {
        dispatch_menu_action(&ToggleViewMode, cx);
    });
    cx.on_action(|_: &ToggleFocusMode, cx| {
        dispatch_menu_action(&ToggleFocusMode, cx);
    });
    cx.on_action(|_: &ToggleTypewriterMode, cx| {
        dispatch_menu_action(&ToggleTypewriterMode, cx);
    });
    cx.on_action(|_: &QuitApplication, cx| {
        dispatch_menu_action(&QuitApplication, cx);
    });
    cx.on_action(|_: &CloseWindow, cx| {
        dispatch_menu_action(&CloseWindow, cx);
    });

    install_menus(cx);
    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use super::{applescript_string_literal, build_menus, shorten_recent_menu_label};
    use crate::components::{
        AddLanguageConfig, AddThemeConfig, CheckForUpdates, ClearRecentFiles, NoRecentFiles,
        OpenRecentFile, SelectLanguage, SelectTheme, ShowAbout, ToggleFocusMode,
        ToggleTypewriterMode, ToggleViewMode, ToggleWorkspace,
    };
    #[cfg(not(target_os = "android"))]
    use crate::components::{SplitTabToNewWindow, ToggleMultiTabMode, ToggleSnapshotRecording};
    use crate::i18n::I18nManager;
    use crate::theme::{THEME_ID_DARK, THEME_ID_LIGHT};
    use rgpui::MenuItem;
    use rgpui::{Bounds, WindowBackgroundAppearance, WindowDecorations, point, px, size};
    use std::path::PathBuf;

    /// 最近文件菜单标签：短路径原样，超长路径省略中间、保留文件名末尾。
    #[test]
    fn recent_menu_label_shrinks_only_long_paths() {
        let short = PathBuf::from(r"C:\docs\one.md");
        assert_eq!(shorten_recent_menu_label(&short), r"C:\docs\one.md");

        let long = PathBuf::from(format!(
            "{}/ very-long-directory-segment /another/deep/nested/folder/my-article.md",
            "C:".to_owned() + &"\\长目录名".repeat(8)
        ));
        let label = shorten_recent_menu_label(&long);
        assert!(label.chars().count() <= super::RECENT_MENU_LABEL_MAX_CHARS);
        assert!(label.starts_with('…'), "超长路径应以省略号开头: {label}");
        assert!(label.ends_with("my-article.md"), "应保留文件名: {label}");
    }

    /// 命令行工具提示文案随语言切换，且占位符都要填上。
    #[test]
    fn cli_tool_messages_are_localized() {
        let zh = I18nManager::new_with_language_id("zh-CN").snapshot();
        let en = I18nManager::new_with_language_id("en-US").snapshot();

        let detail = super::cli_installed_detail(&zh, "/usr/local/bin/rumark");
        assert!(detail.contains("/usr/local/bin/rumark"), "zh: {detail}");
        assert!(
            !detail.contains('{'),
            "zh still has a placeholder: {detail}"
        );

        // 用户取消与真实失败走不同键值。
        let cancelled = super::cli_install_failure_detail(&zh, "User canceled (-128)");
        assert_eq!(cancelled, zh.t("message_cli_install_cancelled", &[]));
        let failed = super::cli_install_failure_detail(&en, "permission denied");
        assert!(failed.contains("permission denied"), "en: {failed}");
        assert_eq!(
            failed,
            en.t(
                "message_cli_install_failed",
                &[("error", "permission denied")]
            )
        );

        let uninstall_failed = super::cli_uninstall_failure_detail(&en, "Operation not permitted");
        assert!(
            uninstall_failed.contains("Operation not permitted"),
            "en: {uninstall_failed}"
        );
    }

    #[test]
    fn window_options_use_transparent_component_titlebar() {
        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(800.0), px(600.0)),
        };
        let options = super::rumark_window_options(bounds);
        // Windows 无边框只认该标记：丢了就会冒出原生标题栏。
        assert!(options.app_owns_titlebar_drag);
        assert_eq!(options.window_decorations, Some(WindowDecorations::Client));
        assert_eq!(
            options.window_background,
            WindowBackgroundAppearance::Opaque
        );
        let titlebar = options.titlebar.expect("titlebar options");
        assert!(titlebar.appears_transparent);
        // 任务栏标题不在选项里带（组件基座默认无标题），运行时由各窗口
        // 经 `set_window_title` 设置——此处只锁定该约定。
        assert!(titlebar.title.is_none());
    }

    /// 取动作菜单项的展示名称（测试辅助）。
    fn action_name(item: &MenuItem) -> &str {
        match item {
            MenuItem::Action { name, .. } => name.as_ref(),
            _ => panic!("expected action menu item"),
        }
    }

    /// 取子菜单项中的子菜单（测试辅助）。
    fn submenu(item: &MenuItem) -> &rgpui::Menu {
        match item {
            MenuItem::Submenu(menu) => menu,
            _ => panic!("expected submenu item"),
        }
    }

    #[test]
    fn applescript_string_literal_escapes_special_characters() {
        assert_eq!(
            applescript_string_literal(r#"/Applications/Rumark "Test".app/Contents/MacOS/rumark"#),
            r#""/Applications/Rumark \"Test\".app/Contents/MacOS/rumark""#
        );
        assert_eq!(
            applescript_string_literal(r#"/Applications/O'Brien\Rumark.app"#),
            r#""/Applications/O'Brien\\Rumark.app""#
        );
    }

    // macOS 下菜单栏为：[Rumark 应用菜单, 文件, 视图, 语言, 主题, 复制排版, 帮助]
    // 其他平台为：      [文件, 视图, 语言, 主题, 复制排版, 帮助]

    #[cfg(target_os = "macos")]
    const VIEW_MENU_INDEX: usize = 2;
    #[cfg(not(target_os = "macos"))]
    const VIEW_MENU_INDEX: usize = 1;

    #[cfg(target_os = "macos")]
    const LANGUAGE_MENU_INDEX: usize = 3;
    #[cfg(not(target_os = "macos"))]
    const LANGUAGE_MENU_INDEX: usize = 2;

    #[cfg(target_os = "macos")]
    const THEME_MENU_INDEX: usize = 4;
    #[cfg(not(target_os = "macos"))]
    const THEME_MENU_INDEX: usize = 3;

    #[cfg(target_os = "macos")]
    const COPY_RICH_MENU_INDEX: usize = 5;
    #[cfg(not(target_os = "macos"))]
    const COPY_RICH_MENU_INDEX: usize = 4;

    #[cfg(target_os = "macos")]
    const HELP_MENU_INDEX: usize = 6;
    #[cfg(not(target_os = "macos"))]
    const HELP_MENU_INDEX: usize = 5;

    #[test]
    fn build_menus_uses_english_fallback_by_default() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        let menu_names = menus
            .iter()
            .map(|menu| menu.name.to_string())
            .collect::<Vec<_>>();

        #[cfg(target_os = "macos")]
        assert_eq!(
            menu_names,
            vec![
                "Rumark",
                "File",
                "View",
                "Language",
                "Theme",
                "Copy Formatted",
                "Help"
            ]
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            menu_names,
            vec![
                "File",
                "View",
                "Language",
                "Theme",
                "Copy Formatted",
                "Help"
            ]
        );

        // 桌面端新建标签居文件菜单首项（Android 为新建文档），新建窗口紧随其后。
        #[cfg(all(target_os = "macos", not(target_os = "android")))]
        assert_eq!(action_name(&menus[1].items[0]), "New Tab");
        #[cfg(all(not(target_os = "macos"), not(target_os = "android")))]
        assert_eq!(action_name(&menus[0].items[0]), "New Tab");
        #[cfg(target_os = "android")]
        assert_eq!(action_name(&menus[0].items[0]), "New Markdown Document");
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[1]), "New Window");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[1]), "New Window");
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[4]), "Open Folder…");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[4]), "Open Folder…");
        #[cfg(target_os = "macos")]
        let import_items = &submenu(&menus[1].items[5]).items;
        #[cfg(not(target_os = "macos"))]
        let import_items = &submenu(&menus[0].items[5]).items;
        assert_eq!(action_name(&import_items[0]), "Import HTML as Markdown");
        assert_eq!(action_name(&import_items[1]), "Import Word as Markdown");

        // 最近文件子菜单位置因平台而异。
        #[cfg(target_os = "macos")]
        assert_eq!(
            submenu(&menus[1].items[6]).name.to_string(),
            "Open Recent File"
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            submenu(&menus[0].items[6]).name.to_string(),
            "Open Recent File"
        );

        // 桌面端关闭标签与新建窗口同在文件菜单中（Android 为关闭窗口）。
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[2]), "Close Tab");
        #[cfg(all(not(target_os = "macos"), not(target_os = "android")))]
        assert_eq!(action_name(&menus[0].items[2]), "Close Tab");
        #[cfg(target_os = "android")]
        assert_eq!(action_name(&menus[0].items[2]), "Close Window");

        // 偏好设置位置因平台而异。
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[0].items[0]), "Preferences");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[7]), "Preferences");

        assert_eq!(
            action_name(&menus[LANGUAGE_MENU_INDEX].items[0]),
            "简体中文"
        );
        assert_eq!(
            action_name(&menus[LANGUAGE_MENU_INDEX].items[1]),
            "\u{2713} English"
        );
    }

    #[test]
    fn build_menus_uses_chinese_language_when_selected() {
        let i18n_manager = I18nManager::new_with_language_id("zh-CN");
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        #[cfg(target_os = "macos")]
        assert_eq!(
            submenu(&menus[1].items[6]).name.to_string(),
            i18n_manager.t("menu_file_recent", &[])
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            submenu(&menus[0].items[6]).name.to_string(),
            i18n_manager.t("menu_file_recent", &[])
        );

        let menu_names = menus
            .iter()
            .map(|menu| menu.name.to_string())
            .collect::<Vec<_>>();

        #[cfg(target_os = "macos")]
        assert_eq!(
            menu_names,
            vec!["Rumark", "文件", "视图", "语言", "主题", "复制排版", "帮助"]
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            menu_names,
            vec!["文件", "视图", "语言", "主题", "复制排版", "帮助"]
        );

        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[0]), "新建标签页");
        #[cfg(all(not(target_os = "macos"), not(target_os = "android")))]
        assert_eq!(action_name(&menus[0].items[0]), "新建标签页");
        #[cfg(target_os = "android")]
        assert_eq!(action_name(&menus[0].items[0]), "新建 Markdown 文档");
        #[cfg(target_os = "macos")]
        assert_eq!(action_name(&menus[1].items[1]), "新建窗口");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(action_name(&menus[0].items[1]), "新建窗口");
        #[cfg(target_os = "macos")]
        let import_item = &menus[1].items[5];
        #[cfg(not(target_os = "macos"))]
        let import_item = &menus[0].items[5];
        let MenuItem::Submenu(import_menu) = import_item else {
            panic!("导入菜单应为二级菜单");
        };
        assert_eq!(import_menu.name.as_ref(), "导入");
        assert_eq!(action_name(&import_menu.items[0]), "导入 HTML 为 Markdown");
        assert_eq!(action_name(&import_menu.items[1]), "导入 Word 为 Markdown");
        assert_eq!(
            action_name(&menus[LANGUAGE_MENU_INDEX].items[0]),
            "✓ 简体中文"
        );
        assert_eq!(action_name(&menus[LANGUAGE_MENU_INDEX].items[1]), "English");
    }

    #[test]
    fn copy_rich_is_top_level_menu() {
        let i18n_manager = I18nManager::new_with_language_id("zh-CN");
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let copy_menu = &menus[COPY_RICH_MENU_INDEX];
        assert_eq!(copy_menu.name.as_ref(), "复制排版");
        let platforms = copy_menu.items.iter().map(action_name).collect::<Vec<_>>();
        assert_eq!(
            platforms,
            vec![
                "通用（掘金 / CSDN / 博客）",
                "微信公众号",
                "知乎",
                "今日头条",
            ]
        );
        // 旧的「文件 → 导出 → 复制排版」多级入口不再重复出现。
        #[cfg(not(target_os = "android"))]
        {
            #[cfg(target_os = "macos")]
            let file_menu = &menus[1];
            #[cfg(not(target_os = "macos"))]
            let file_menu = &menus[0];
            let export_index = file_menu
                .items
                .iter()
                .position(|item| matches!(item, MenuItem::Submenu(m) if m.name.as_ref() == "导出"))
                .expect("桌面文件菜单应含导出子菜单");
            let export_menu = submenu(&file_menu.items[export_index]);
            assert!(
                !export_menu.items.iter().any(
                    |item| matches!(item, MenuItem::Submenu(m) if m.name.as_ref() == "复制排版")
                ),
                "复制排版不应再藏在导出子菜单中"
            );
        }
    }

    #[test]
    fn language_menu_items_dispatch_select_language_actions() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        match &menus[LANGUAGE_MENU_INDEX].items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<SelectLanguage>()
                    .expect("language item should dispatch SelectLanguage");
                assert_eq!(action.language_id, "zh-CN");
            }
            _ => panic!("expected language action item"),
        }
    }

    #[test]
    fn recent_files_submenu_uses_empty_state_when_history_is_empty() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        // macOS 下文件菜单序号为 1，其中打开最近文件为第 3 项；其他平台文件菜单序号为 0，同样第 3 项。
        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[6]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[6]);

        assert_eq!(recent_menu.name.to_string(), "Open Recent File");
        assert_eq!(recent_menu.items.len(), 1);
        assert_eq!(action_name(&recent_menu.items[0]), "No Recent Files");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<NoRecentFiles>());
            }
            _ => panic!("expected empty recent-file action item"),
        }
    }

    #[test]
    fn recent_files_submenu_dispatches_path_actions() {
        let i18n_manager = I18nManager::default();
        let recent_files = vec![
            PathBuf::from(r"C:\docs\one.md"),
            PathBuf::from(r"D:\notes\two.markdown"),
        ];
        let menus = build_menus(
            "rumark",
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &recent_files,
        );

        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[6]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[6]);

        assert_eq!(recent_menu.items.len(), 4);
        assert_eq!(action_name(&recent_menu.items[0]), r"C:\docs\one.md");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<OpenRecentFile>()
                    .expect("recent file should dispatch OpenRecentFile");
                assert_eq!(action.path, r"C:\docs\one.md");
            }
            _ => panic!("expected recent-file action item"),
        }
        assert_eq!(action_name(&recent_menu.items[1]), r"D:\notes\two.markdown");
        assert!(matches!(recent_menu.items[2], MenuItem::Separator));
        assert_eq!(action_name(&recent_menu.items[3]), "Clear Recent Files");
        match &recent_menu.items[3] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ClearRecentFiles>());
            }
            _ => panic!("expected clear-recent-files action item"),
        }
    }

    /// 超长路径的菜单标签被缩短，但动作里仍保留完整路径用于打开。
    #[test]
    fn long_recent_path_keeps_full_path_in_action() {
        let i18n_manager = I18nManager::default();
        let full = format!(r"C:\{}\my-article.md", "长目录名".repeat(12));
        let recent_files = vec![PathBuf::from(&full)];
        let menus = build_menus(
            "rumark",
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &recent_files,
        );

        #[cfg(target_os = "macos")]
        let recent_menu = submenu(&menus[1].items[6]);
        #[cfg(not(target_os = "macos"))]
        let recent_menu = submenu(&menus[0].items[6]);

        let label = action_name(&recent_menu.items[0]);
        assert!(label.chars().count() <= super::RECENT_MENU_LABEL_MAX_CHARS);
        assert!(label.starts_with('…'), "标签应被缩短: {label}");
        match &recent_menu.items[0] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<OpenRecentFile>()
                    .expect("recent file should dispatch OpenRecentFile");
                assert_eq!(action.path, full, "动作必须保留完整路径");
            }
            _ => panic!("expected recent-file action item"),
        }
    }

    #[test]
    fn config_import_items_are_bottom_menu_actions() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );

        let language_items = &menus[LANGUAGE_MENU_INDEX].items;
        assert!(matches!(
            language_items[language_items.len() - 2],
            MenuItem::Separator
        ));
        assert_eq!(
            action_name(&language_items[language_items.len() - 1]),
            "Add Language Config"
        );
        match &language_items[language_items.len() - 1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<AddLanguageConfig>());
            }
            _ => panic!("expected add language config action item"),
        }

        let theme_items = &menus[THEME_MENU_INDEX].items;
        assert_eq!(theme_items.len(), 4);
        assert_eq!(action_name(&theme_items[0]), "\u{2713} Rumark");
        assert_eq!(action_name(&theme_items[1]), "Rumark Light");
        match &theme_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<SelectTheme>());
            }
            _ => panic!("expected select theme action item"),
        }
        assert!(matches!(theme_items[2], MenuItem::Separator));
        assert_eq!(action_name(&theme_items[3]), "Add Theme Config");
        match &theme_items[3] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<AddThemeConfig>());
            }
            _ => panic!("expected add theme config action item"),
        }
    }

    #[test]
    fn theme_menu_marks_selected_builtin_light_theme() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_LIGHT,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let theme_items = &menus[THEME_MENU_INDEX].items;

        assert_eq!(action_name(&theme_items[0]), "Rumark");
        assert_eq!(action_name(&theme_items[1]), "\u{2713} Rumark Light");
        match &theme_items[1] {
            MenuItem::Action { action, .. } => {
                let action = action
                    .as_any()
                    .downcast_ref::<SelectTheme>()
                    .expect("light theme item should dispatch SelectTheme");
                assert_eq!(action.theme_id, "rumark-light");
            }
            _ => panic!("expected light theme action item"),
        }
    }

    #[test]
    fn view_menu_exposes_focus_typewriter_and_view_actions() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let view_items = &menus[VIEW_MENU_INDEX].items;
        #[cfg(target_os = "android")]
        assert_eq!(view_items.len(), 5);
        #[cfg(not(target_os = "android"))]
        assert_eq!(view_items.len(), 10);
        match &view_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ToggleViewMode>());
            }
            _ => panic!("expected toggle view mode item"),
        }
        match &view_items[1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ToggleWorkspace>());
            }
            _ => panic!("expected toggle workspace item"),
        }
        // Android 单窗口且没有快照侧栏，不展示多标签与快照开关。
        #[cfg(not(target_os = "android"))]
        {
            match &view_items[2] {
                MenuItem::Action { action, .. } => {
                    assert!(action.as_any().is::<ToggleMultiTabMode>());
                }
                _ => panic!("expected toggle multi tab item"),
            }
            match &view_items[3] {
                MenuItem::Action { action, .. } => {
                    assert!(action.as_any().is::<ToggleSnapshotRecording>());
                }
                _ => panic!("expected toggle snapshot recording item"),
            }
            assert!(matches!(view_items[4], MenuItem::Separator));
        }
        #[cfg(target_os = "android")]
        let focus_index = 2;
        #[cfg(not(target_os = "android"))]
        {
            match &view_items[5] {
                MenuItem::Action { action, .. } => {
                    assert!(action.as_any().is::<SplitTabToNewWindow>());
                }
                _ => panic!("expected split tab item"),
            }
            assert!(matches!(&view_items[6], MenuItem::Submenu(menu)
                if menu.name.as_ref() == "Merge Window Into"));
        }
        #[cfg(not(target_os = "android"))]
        let focus_index = 8;
        match &view_items[focus_index] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ToggleFocusMode>());
            }
            _ => panic!("expected toggle focus mode item"),
        }
        match &view_items[focus_index + 1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ToggleTypewriterMode>());
            }
            _ => panic!("expected toggle typewriter mode item"),
        }
    }

    #[test]
    fn theme_menu_groups_common_and_more_themes() {
        let i18n_manager = I18nManager::default();
        let entries = vec![
            crate::theme::ThemeCatalogEntry {
                id: THEME_ID_DARK.into(),
                name: "Rumark".into(),
            },
            crate::theme::ThemeCatalogEntry {
                id: THEME_ID_LIGHT.into(),
                name: "Rumark Light".into(),
            },
            crate::theme::ThemeCatalogEntry {
                id: "Catppuccin Latte".into(),
                name: "Catppuccin Latte".into(),
            },
            crate::theme::ThemeCatalogEntry {
                id: "Adventure".into(),
                name: "Adventure".into(),
            },
            crate::theme::ThemeCatalogEntry {
                id: "Ayu Dark".into(),
                name: "Ayu Dark".into(),
            },
        ];
        let menus = build_menus(THEME_ID_LIGHT, &entries, &i18n_manager, &[]);
        let theme_items = &menus[THEME_MENU_INDEX].items;

        // 常用主题：内置两套 + Catppuccin Latte；其余进「More Themes」子菜单。
        assert_eq!(action_name(&theme_items[0]), "Rumark");
        assert_eq!(action_name(&theme_items[1]), "\u{2713} Rumark Light");
        assert_eq!(action_name(&theme_items[2]), "Catppuccin Latte");
        assert!(matches!(theme_items[3], MenuItem::Separator));
        let more = submenu(&theme_items[4]);
        assert_eq!(more.name.to_string(), "More Themes");
        assert_eq!(more.items.len(), 2);
        assert_eq!(action_name(&more.items[0]), "Adventure");
        assert_eq!(action_name(&more.items[1]), "Ayu Dark");
        assert!(matches!(theme_items[5], MenuItem::Separator));
        assert_eq!(action_name(&theme_items[6]), "Add Theme Config");
    }

    #[test]
    fn help_menu_first_item_is_check_updates() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let help_items = &menus[HELP_MENU_INDEX].items;

        match &help_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<CheckForUpdates>());
            }
            _ => panic!("expected check updates action item"),
        }
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn help_menu_contains_check_updates_and_about() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let help_items = &menus[HELP_MENU_INDEX].items;

        assert_eq!(help_items.len(), 2);
        match &help_items[0] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<CheckForUpdates>());
            }
            _ => panic!("expected check updates action item"),
        }
        match &help_items[1] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ShowAbout>());
            }
            _ => panic!("expected about action item"),
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn help_menu_contains_cli_and_about_on_macos() {
        let i18n_manager = I18nManager::default();
        let menus = build_menus(
            THEME_ID_DARK,
            &crate::theme::bundled_theme_catalog(),
            &i18n_manager,
            &[],
        );
        let help_items = &menus[HELP_MENU_INDEX].items;

        // 依次为检查更新、分隔符、安装/卸载命令行工具、分隔符、关于。
        assert_eq!(help_items.len(), 5);
        assert!(matches!(help_items[3], MenuItem::Separator));
        match &help_items[4] {
            MenuItem::Action { action, .. } => {
                assert!(action.as_any().is::<ShowAbout>());
            }
            _ => panic!("expected about action item"),
        }
    }

    #[test]
    fn view_menu_marks_active_modes_and_offers_exit_labels() {
        let i18n_manager = I18nManager::default();
        let entries = crate::theme::bundled_theme_catalog();
        let active = super::ViewMenuState {
            focus_mode: true,
            typewriter_mode: true,
            source_view: true,
            workspace_open: true,
            multi_tab_enabled: true,
            snapshot_enabled: true,
        };
        let menus =
            super::build_menus_with_view_state(THEME_ID_DARK, &entries, &i18n_manager, &[], active);
        let view_items = &menus[VIEW_MENU_INDEX].items;
        assert_eq!(view_items.len(), 10);
        assert!(view_items[0].is_checked());
        assert!(view_items[1].is_checked());
        assert!(view_items[2].is_checked());
        assert!(view_items[3].is_checked());
        assert!(matches!(view_items[4], MenuItem::Separator));
        assert_eq!(action_name(&view_items[8]), "Exit Focus Mode");
        assert!(view_items[8].is_checked());
        assert_eq!(action_name(&view_items[9]), "Exit Typewriter Mode");
        assert!(view_items[9].is_checked());

        // 关闭后回到「切换…」文案且不勾选。
        let inactive = super::build_menus_with_view_state(
            THEME_ID_DARK,
            &entries,
            &i18n_manager,
            &[],
            super::ViewMenuState::default(),
        );
        let view_items = &inactive[VIEW_MENU_INDEX].items;
        assert!(!view_items[0].is_checked());
        assert_eq!(action_name(&view_items[8]), "Toggle Focus Mode");
        assert!(!view_items[8].is_checked());
        assert_eq!(action_name(&view_items[9]), "Toggle Typewriter Mode");
    }
}
