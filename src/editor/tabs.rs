//! 桌面端多标签页容器与标签栏。
//!
//! 窗口根视图是 [`EditorTabs`]，每个标签持有一个独立的子 `Entity<Editor>`，
//! 只把当前激活的子编辑器挂进渲染树（工作区侧栏、大纲、查找栏、状态栏与标题栏
//! 菜单因此都沿用各自文档的状态）。非激活标签的块树、撤销栈、滚动偏移与
//! 草稿任务都保留在实体字段里，切回时原样恢复。
//!
//! Android 单窗口语义特殊，仍直接使用单个 `Editor` 作为窗口根视图，不走本模块。

use std::path::{Path, PathBuf};

use rgpui::prelude::FluentBuilder as _;
use rgpui::*;

#[cfg(all(not(feature = "tui"), not(target_os = "android")))]
use super::tab_drag::{self, TabDragPayload};
use super::{Editor, PendingReveal, workspace::WorkspacePanelSection};
use crate::i18n::I18nSnapshot;
use crate::theme::ThemeDimensions;

/// 标签栏高度（像素）。
const TAB_BAR_HEIGHT: f32 = 34.0;

/// 桌面端标签重排的位移动画状态：记录刚发生位置变化的标签起始偏移，
/// 渲染时由 `with_animation` 在 140ms 内插值到 0，避免拖拽时标签瞬间跳位。
#[cfg(all(not(feature = "tui"), not(target_os = "android")))]
#[derive(Default)]
struct TabStripMotion {
    seq: u64,
    offsets: Vec<(EntityId, f32)>,
}

#[cfg(all(not(feature = "tui"), not(target_os = "android")))]
impl TabStripMotion {
    /// 近似单个标签宽度，用于估算重排时的起始偏移（真实宽度随标题变化）。
    const APPROX_TAB_WIDTH: f32 = 180.0;

    fn record_move(&mut self, from: usize, to: usize, tabs: &[Entity<Editor>]) {
        self.seq += 1;
        self.offsets.clear();
        let width = Self::APPROX_TAB_WIDTH;
        for (index, editor) in tabs.iter().enumerate() {
            let offset = if index == to {
                (from as f32 - to as f32) * width
            } else if from < to && index > from && index <= to {
                width
            } else if from > to && index >= to && index < from {
                -width
            } else {
                0.0
            };
            if offset.abs() > 0.5 {
                self.offsets.push((editor.entity_id(), offset));
            }
        }
    }
}

/// 子标签发给宿主 [`EditorTabs`] 的事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditorTabEvent {
    /// 用户已完成未保存确认（放弃修改或保存成功），宿主直接移除该标签，不再二次询问。
    CloseTabConfirmed,
}

impl EventEmitter<EditorTabEvent> for Editor {}

/// 桌面端一个编辑器窗口的多标签根视图。
///
/// 工作区是窗口级概念，且遵循 IDE 语义：只有「打开文件夹」才会建立工作区，
/// 根目录 [`workspace_root`](Self::workspace_root) 锁定为该文件夹，切标签或打开
/// 其它文件夹的单个文件都不改变；侧栏展开状态 [`workspace_is_open`](Self::workspace_is_open)
/// 同样窗口级共享，切标签时侧栏不跳动。打开/拖入单个文件只是普通文档标签，不带工作区；
/// 大纲仍跟随当前激活标签的文档。
pub(crate) struct EditorTabs {
    tabs: Vec<Entity<Editor>>,
    /// 与 `tabs` 下标一一对应的观察与事件订阅，移除标签时一起释放。
    tab_subscriptions: Vec<Vec<Subscription>>,
    active: usize,
    close_guard_installed: bool,
    window_handle: AnyWindowHandle,
    tab_scroll: ScrollHandle,
    /// 窗口级工作区根目录：仅「打开文件夹」建立，锁定后在本窗口内保持不变。
    workspace_root: Option<PathBuf>,
    /// 窗口级工作区侧栏开关：切换标签时保持一致。
    workspace_is_open: bool,
    workspace_panel_section: WorkspacePanelSection,
    /// 拖拽重排/合并进来的标签动画状态（仅桌面）。
    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    tab_motion: TabStripMotion,
    /// 最近通过拆分/合并接管的标签实体，渲染时做淡入滑入动画。
    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    adopted_entities: Vec<(EntityId, u64)>,
    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    adopted_seq: u64,
}

impl EditorTabs {
    fn empty(window_handle: AnyWindowHandle) -> Self {
        Self {
            tabs: Vec::new(),
            tab_subscriptions: Vec::new(),
            active: 0,
            close_guard_installed: false,
            window_handle,
            tab_scroll: ScrollHandle::new(),
            workspace_root: None,
            workspace_is_open: false,
            workspace_panel_section: WorkspacePanelSection::Files,
            #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
            tab_motion: TabStripMotion::default(),
            #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
            adopted_entities: Vec::new(),
            #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
            adopted_seq: 0,
        }
    }

    /// 以首个标签内容创建普通多标签窗口（打开单个文件或空白窗口，无工作区）。
    pub(crate) fn new(
        window_handle: AnyWindowHandle,
        markdown: String,
        file_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut tabs_state = Self::empty(window_handle);
        tabs_state.push_child_editor(cx, |cx| Editor::from_markdown(cx, markdown, file_path));
        tabs_state
    }

    /// 以迁移过来的子编辑器创建多标签窗口（标签拆分），完整保留其编辑状态。
    pub(crate) fn from_editor(
        window_handle: AnyWindowHandle,
        editor: Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut tabs_state = Self::empty(window_handle);
        tabs_state.adopt_editor(editor, cx);
        tabs_state
    }

    /// 以「打开文件夹」建立工作区窗口：首个标签为空白文档，工作区根锁定为 `folder`，并显示文件树。
    pub(crate) fn new_with_workspace(
        window_handle: AnyWindowHandle,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut tabs_state = Self::new(window_handle, String::new(), None, cx);
        tabs_state.workspace_root = Some(folder.clone());
        tabs_state.workspace_is_open = true;
        let child = tabs_state.active_editor_entity();
        child.update(cx, |editor, cx| {
            editor.apply_window_workspace(Some(folder), true, cx);
            editor.workspace.panel_section = tabs_state.workspace_panel_section;
        });
        tabs_state
    }

    /// 在当前空白窗口中建立工作区并立即显示文件树。
    pub(crate) fn set_workspace_root(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace_root = Some(folder.clone());
        self.workspace_is_open = true;
        self.workspace_panel_section = WorkspacePanelSection::Files;
        let child = self.active_editor_entity();
        child.update(cx, |editor, cx| {
            editor.workspace.panel_section = WorkspacePanelSection::Files;
            editor.apply_window_workspace(Some(folder), true, cx);
            editor.sync_view_menu(cx);
        });
        window.activate_window();
        cx.notify();
    }

    /// 窗口级工作区根目录（仅「打开文件夹」建立，锁定后不变）。
    #[cfg(test)]
    pub(crate) fn locked_workspace_root(&self) -> Option<&Path> {
        self.workspace_root.as_deref()
    }

    /// 窗口级工作区侧栏是否展开（测试用）。
    #[cfg(test)]
    pub(crate) fn is_workspace_open(&self) -> bool {
        self.workspace_is_open
    }

    /// 切换侧栏开关：有文件夹工作区时显示文件树，无文件夹时显示当前文档的快照版本。
    pub(crate) fn toggle_workspace_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace_is_open = !self.workspace_is_open;
        if self.workspace_is_open
            && !crate::config::EditorSettings::multi_tab_enabled(cx)
            && self.workspace_root.is_none()
        {
            self.workspace_panel_section = WorkspacePanelSection::Snapshots;
        }
        let child = self.active_editor_entity();
        child.update(cx, |editor, cx| {
            editor.workspace.panel_section = self.workspace_panel_section;
            editor.apply_window_workspace(self.workspace_root.clone(), self.workspace_is_open, cx);
            editor.sync_view_menu(cx);
        });
        window.activate_window();
        cx.notify();
    }

    pub(super) fn select_sidebar_panel(
        &mut self,
        panel: WorkspacePanelSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace_panel_section = panel;
        self.workspace_is_open = true;
        let child = self.active_editor_entity();
        child.update(cx, |editor, cx| {
            editor.workspace.panel_section = panel;
            editor.apply_window_workspace(self.workspace_root.clone(), true, cx);
            editor.sync_view_menu(cx);
        });
        window.activate_window();
        cx.notify();
    }

    /// 当前激活标签的子编辑器实体。
    pub(crate) fn active_editor_entity(&self) -> Entity<Editor> {
        self.tabs[self.active].clone()
    }

    /// 当前激活标签下标。
    pub(crate) fn active_index(&self) -> usize {
        self.active
    }

    /// 判断给定实体是否为当前激活标签的子编辑器。
    pub(crate) fn is_active_editor(&self, entity_id: EntityId) -> bool {
        self.tabs
            .get(self.active)
            .is_some_and(|editor| editor.entity_id() == entity_id)
    }

    /// 当前标签数（测试用）。
    #[cfg(test)]
    pub(crate) fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub(crate) fn has_multiple_tabs(&self) -> bool {
        self.tabs.len() > 1
    }

    /// 所有标签的子编辑器实体（跨标签查找已打开文件、双向链接根目录汇总用）。
    pub(crate) fn all_editor_entities(&self) -> Vec<Entity<Editor>> {
        self.tabs.clone()
    }

    /// 按下标读取标签实体（测试用）。
    #[cfg(test)]
    pub(crate) fn editor_at(&self, index: usize) -> Option<Entity<Editor>> {
        self.tabs.get(index).cloned()
    }

    /// 创建并登记一个新的子标签实体（不自动切换过去，由调用方决定激活位置）。
    fn push_child_editor(
        &mut self,
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Context<Editor>) -> Editor,
    ) -> Entity<Editor> {
        let host_weak = cx.weak_entity();
        let workspace_root = self.workspace_root.clone();
        let workspace_is_open = self.workspace_is_open;
        let workspace_panel_section = self.workspace_panel_section;
        let editor = cx.new(|cx| {
            let mut editor = build(cx);
            editor.tabs_host = Some(host_weak);
            // 窗口关闭守卫由 EditorTabs 统一安装，子编辑器不再重复挂守卫，但保持标记为真。
            editor.close_guard_installed = true;
            editor.workspace.root = workspace_root;
            editor.workspace.is_open = workspace_is_open;
            editor.workspace.panel_section = workspace_panel_section;
            editor
        });
        let subscriptions = vec![
            cx.observe(&editor, |_this, _editor, cx| cx.notify()),
            cx.subscribe(
                &editor,
                |this, emitter, event: &EditorTabEvent, cx| match event {
                    EditorTabEvent::CloseTabConfirmed => {
                        this.remove_tab_entity(&emitter, cx);
                    }
                },
            ),
        ];
        self.tabs.push(editor.clone());
        self.tab_subscriptions.push(subscriptions);
        editor
    }

    /// 接管一个已存在的子编辑器实体（标签拆分 / 窗口合并），重建宿主指向与订阅。
    fn adopt_editor(&mut self, editor: Entity<Editor>, cx: &mut Context<Self>) {
        let host_weak = cx.weak_entity();
        let workspace_root = self.workspace_root.clone();
        let workspace_is_open = self.workspace_is_open;
        let workspace_panel_section = self.workspace_panel_section;
        editor.update(cx, |editor, cx| {
            editor.tabs_host = Some(host_weak);
            editor.close_guard_installed = true;
            editor.workspace.root = workspace_root;
            editor.workspace.is_open = workspace_is_open;
            editor.workspace.panel_section = workspace_panel_section;
            cx.notify();
        });
        let subscriptions = vec![
            cx.observe(&editor, |_this, _editor, cx| cx.notify()),
            cx.subscribe(
                &editor,
                |this, emitter, event: &EditorTabEvent, cx| match event {
                    EditorTabEvent::CloseTabConfirmed => {
                        this.remove_tab_entity(&emitter, cx);
                    }
                },
            ),
        ];
        self.tabs.push(editor.clone());
        self.tab_subscriptions.push(subscriptions);
        #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
        {
            self.adopted_seq += 1;
            self.adopted_entities
                .push((editor.entity_id(), self.adopted_seq));
        }
    }

    /// 当前是否有标签正在显示未保存/替换/新建确认对话框。
    ///
    /// 框架对话框挂在窗口 `Root` 上，确认按钮闭包又捕获具体子实体；在确认完成前
    /// 切换或批量关闭标签会让「隐藏的确认框」失去对应文档视图，因此一律先挡住切换。
    fn modal_confirm_open(&self, cx: &App) -> bool {
        self.tabs.iter().any(|editor| {
            editor.read_with(cx, |editor, _| {
                editor.show_unsaved_changes_dialog
                    || editor.show_drop_replace_dialog
                    || editor.show_new_document_dialog
                    || editor.has_tui_modal_prompt()
            })
        })
    }

    /// 查找 `file_path` 已打开的标签下标。
    pub(crate) fn find_tab_by_path(&self, path: &Path, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|editor| {
            editor.read_with(cx, |editor, _| editor.file_path.as_deref() == Some(path))
        })
    }

    fn tab_index_of(&self, target: &Entity<Editor>) -> Option<usize> {
        self.tabs.iter().position(|editor| editor == target)
    }

    /// 切换到指定下标的标签（带模态确认框守卫、焦点与菜单状态交接）。
    pub(crate) fn set_active_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.tabs.len() || self.modal_confirm_open(cx) {
            return;
        }
        if self.active == index {
            window.activate_window();
            return;
        }
        let old_active = self.tabs[self.active].clone();
        old_active.update(cx, |editor, cx| {
            editor.prepare_tab_deactivate(cx);
        });
        // 窗口级工作区开关由当前激活标签携带；切走时回收，切来时下发，保证侧栏不跳动。
        let workspace_is_open = old_active.read_with(cx, |editor, _| editor.workspace.is_open);
        self.workspace_is_open = workspace_is_open;
        self.active = index;
        let new_active = self.tabs[self.active].clone();
        new_active.update(cx, |editor, cx| {
            editor.workspace.panel_section = self.workspace_panel_section;
            editor.apply_window_workspace(self.workspace_root.clone(), self.workspace_is_open, cx);
            editor.prepare_tab_activate(window, cx);
        });
        window.activate_window();
        cx.notify();
    }

    /// 桌面端标签总数（供拖拽会话查询）。
    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    pub(crate) fn tab_count_desktop(&self) -> usize {
        self.tabs.len()
    }

    /// Move a tab and keep the same document active after its index changes.
    pub(crate) fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        let subscriptions = self.tab_subscriptions.remove(from);
        self.tabs.insert(to, tab);
        self.tab_subscriptions.insert(to, subscriptions);
        self.active = if self.active == from {
            to
        } else if from < self.active && to >= self.active {
            self.active - 1
        } else if from > self.active && to <= self.active {
            self.active + 1
        } else {
            self.active
        };
        #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
        self.tab_motion.record_move(from, to, &self.tabs);
        cx.notify();
    }

    /// 同文件已在别处打开时按单实例规则收口：移除干净源标签、保留脏标签并提示，
    /// 延后激活已打开该文件的窗口与标签。返回 true 表示已接管，调用方不再迁移/拆窗。
    #[cfg(all(
        not(feature = "tui"),
        not(target_os = "android"),
        not(target_family = "wasm")
    ))]
    fn activate_existing_document_for_tab(
        &mut self,
        index: usize,
        existing_window: AnyWindowHandle,
        existing_entity: Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> bool {
        let dragged = self.tabs[index].clone();
        let dirty = dragged.read_with(cx, |editor, _| editor.document_dirty);
        if !dirty {
            self.remove_tab_at(index, cx);
        }
        let source = self.window_handle;
        cx.defer(move |app| {
            crate::app_menu::activate_open_document(&existing_window, &existing_entity, app);
            if dirty {
                let _ = source.update(app, |_, window, cx| {
                    let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
                    let title = i18n.t("tab_drag_dirty_kept_title", &[]);
                    let detail = i18n.t("tab_drag_dirty_kept_detail", &[]);
                    let ok = i18n.t("dialog_ok", &[]);
                    let buttons = [ok.as_str()];
                    let prompt =
                        window.prompt(PromptLevel::Info, &title, Some(&detail), &buttons, cx);
                    cx.spawn(async move |_| {
                        let _ = prompt.await;
                    })
                    .detach();
                });
            }
        });
        cx.notify();
        true
    }

    /// 把单个标签（连同编辑器完整状态）迁移到目标窗口并激活，用于拖拽合并。
    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    pub(crate) fn move_tab_to_window(
        &mut self,
        index: usize,
        target: WindowHandle<EditorTabs>,
        cx: &mut Context<Self>,
    ) {
        if !crate::config::EditorSettings::multi_tab_enabled(cx)
            || AnyWindowHandle::from(target) == self.window_handle
            || self.modal_confirm_open(cx)
            || index >= self.tabs.len()
        {
            return;
        }
        // 打开与拖动保持同一单实例规则：同文件已在别处打开时只激活它，不重复迁入。
        let dragged = self.tabs[index].clone();
        let path = dragged.read_with(cx, |editor, _| editor.file_path.clone());
        if let Some(path) = path
            && let Some((existing_window, existing_entity)) =
                crate::app_menu::find_open_document_readonly(
                    cx,
                    &path,
                    Some(self.window_handle),
                    Some(dragged.entity_id()),
                )
        {
            self.activate_existing_document_for_tab(index, existing_window, existing_entity, cx);
            return;
        }
        let target_blocked = target
            .read_with(cx, |tabs, _| tabs.modal_confirm_open(cx))
            .unwrap_or(true);
        if target_blocked {
            return;
        }
        let editor = self.tabs.remove(index);
        let subscriptions = self.tab_subscriptions.remove(index);
        let adopted = target
            .update(cx, |target_tabs, window, cx| {
                if target_tabs.modal_confirm_open(cx) {
                    return false;
                }
                let new_index = target_tabs.tabs.len();
                target_tabs.adopt_editor(editor.clone(), cx);
                target_tabs.set_active_tab(new_index, window, cx);
                window.activate_window();
                true
            })
            .unwrap_or(false);
        if !adopted {
            self.tabs.insert(index, editor);
            self.tab_subscriptions.insert(index, subscriptions);
            return;
        }

        if self.tabs.is_empty() {
            let handle = self.window_handle;
            cx.defer(move |app| {
                let _ = handle.update(app, |_root, window, _app| window.remove_window());
            });
            cx.notify();
            return;
        }
        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        let active = self.tabs[self.active].clone();
        let handle = self.window_handle;
        cx.defer(move |app| {
            let is_dirty = active.read_with(app, |editor, _| editor.document_dirty);
            active.update(app, |editor, cx| {
                editor.prepare_tab_activate_focus_only(cx);
                cx.notify();
            });
            let _ = handle.update(app, |_root, window, _app| {
                window.set_window_edited(is_dirty);
            });
        });
        cx.notify();
    }

    /// 激活包含指定子编辑器实体的标签；若不在本容器则返回 false。
    pub(crate) fn activate_entity_tab(
        &mut self,
        target: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.tab_index_of(target) else {
            return false;
        };
        self.set_active_tab(index, window, cx);
        true
    }

    /// 新建一个空白标签并切换过去；关闭多标签时改为开一个空白窗口。
    pub(crate) fn add_blank_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::config::EditorSettings::multi_tab_enabled(cx) {
            // TUI 单窗口不能另开窗口（会顶掉当前窗口丢文档），改为在当前编辑器走新建流程，
            // 脏文档会先弹保存确认。
            #[cfg(feature = "tui")]
            {
                let target = self.active_editor_entity();
                target.update(cx, |editor, cx| editor.request_new_document(window, cx));
                window.activate_window();
                cx.notify();
                return;
            }
            #[cfg(not(feature = "tui"))]
            {
                crate::app_menu::open_editor_window(cx, String::new(), None);
                return;
            }
        }
        if self.modal_confirm_open(cx) {
            return;
        }
        let new_index = self.tabs.len();
        self.push_child_editor(cx, |cx| Editor::from_markdown(cx, String::new(), None));
        self.switch_to_new_tab(new_index, window, cx);
    }

    /// 在标签列表末尾加入一个已构造好的子编辑器并切换过去（内部用）。
    fn switch_to_new_tab(&mut self, new_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.set_active_tab(new_index, window, cx);
    }

    /// 在工作区/侧边栏/双击链路等场景打开一个本地文件到标签：
    /// 已在其它标签打开则切过去；当前是空白未命名标签则就地载入；否则新开一个标签。
    pub(crate) fn open_path_in_tab(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_in_tab_with_reveal(path, None, window, cx);
    }

    /// 同 `open_path_in_tab`，并在载入目标文档后定位到 `reveal` 指定的行/关键词。
    pub(super) fn open_path_in_tab_with_reveal(
        &mut self,
        path: PathBuf,
        reveal: Option<PendingReveal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_confirm_open(cx) {
            return;
        }
        // 关闭多标签时「一个文件一个窗口」：来自文件树、拖放、双向链接等的打开请求
        // 一律改开新窗口，而不是在当前窗口追加标签。
        if !crate::config::EditorSettings::multi_tab_enabled(cx) {
            // TUI 单窗口不能另开窗口（会顶掉当前窗口），继续走标签内打开，保留当前文档。
            #[cfg(not(feature = "tui"))]
            {
                cx.spawn(async move |_this, cx| {
                    cx.update(move |cx| {
                        let handle = crate::app_menu::open_editor_window_loading(cx, path.clone());
                        if let Some(reveal) = reveal {
                            let _ = handle.update(cx, |editor, _, _| {
                                editor.pending_reveal = Some(reveal);
                            });
                        }
                        crate::app_menu::record_recent_file_and_refresh(&path, cx);
                    });
                })
                .detach();
                return;
            }
        }
        if let Some(index) = self.find_tab_by_path(&path, cx) {
            self.set_active_tab(index, window, cx);
            let target = self.tabs[self.active].clone();
            target.update(cx, |editor, cx| {
                if let Some(reveal) = reveal {
                    editor.pending_reveal = Some(reveal);
                }
                editor.apply_pending_reveal(cx);
            });
            return;
        }
        // 与文件拖动共用单实例规则：同文件已在其它窗口打开时，激活那个窗口，不另开标签。
        #[cfg(all(
            not(feature = "tui"),
            not(target_os = "android"),
            not(target_family = "wasm")
        ))]
        {
            let existing = crate::app_menu::find_open_document_readonly(
                cx,
                &path,
                Some(window.window_handle()),
                None,
            );
            if let Some((existing_window, existing_entity)) = existing {
                cx.defer(move |app| {
                    crate::app_menu::activate_open_document(
                        &existing_window,
                        &existing_entity,
                        app,
                    );
                    if let Some(reveal) = reveal {
                        existing_entity.update(app, |editor, cx| {
                            editor.pending_reveal = Some(reveal);
                            editor.apply_pending_reveal(cx);
                        });
                    }
                });
                return;
            }
        }
        let reuse_active =
            self.tabs[self.active].read_with(cx, |editor, cx| editor.is_blank_document(cx));
        let target = if reuse_active {
            self.active_editor_entity()
        } else {
            let new_index = self.tabs.len();
            self.push_child_editor(cx, |cx| Editor::from_markdown(cx, String::new(), None));
            self.switch_to_new_tab(new_index, window, cx);
            self.tabs[new_index].clone()
        };
        let window_handle = window.window_handle();
        target.update(cx, |editor, cx| {
            if let Some(reveal) = reveal {
                editor.pending_reveal = Some(reveal);
            }
            editor.load_document_from_path_async(path, window_handle, cx);
        });
        window.activate_window();
        cx.notify();
    }

    /// 打开导入得到的 Markdown（或外部传入文本）：优先复用当前空白标签，否则新开标签。
    pub(crate) fn open_imported_markdown(
        &mut self,
        markdown: String,
        mark_dirty: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_confirm_open(cx) {
            return;
        }
        if !crate::config::EditorSettings::multi_tab_enabled(cx) {
            let reuse_active =
                self.tabs[self.active].read_with(cx, |editor, cx| editor.is_blank_document(cx));
            if reuse_active {
                let target = self.active_editor_entity();
                target.update(cx, |editor, cx| {
                    editor.replace_document_from_markdown(markdown, None, cx);
                    if mark_dirty {
                        editor.mark_dirty(cx);
                    }
                });
                window.activate_window();
                cx.notify();
                return;
            }
            // TUI 单窗口不能另开窗口（会顶掉当前窗口），继续走下方标签内导入逻辑。
            #[cfg(not(feature = "tui"))]
            {
                cx.spawn(async move |_this, cx| {
                    cx.update(move |cx| {
                        let handle = crate::app_menu::open_editor_window(cx, markdown, None);
                        let _ = handle.update(cx, |editor, _, cx| editor.mark_dirty(cx));
                    });
                })
                .detach();
                return;
            }
        }
        let reuse_active =
            self.tabs[self.active].read_with(cx, |editor, cx| editor.is_blank_document(cx));
        let target = if reuse_active {
            self.active_editor_entity()
        } else {
            let new_index = self.tabs.len();
            self.push_child_editor(cx, |cx| Editor::from_markdown(cx, String::new(), None));
            self.switch_to_new_tab(new_index, window, cx);
            self.tabs[new_index].clone()
        };
        target.update(cx, |editor, cx| {
            if markdown.len() >= crate::editor::DEFERRED_LOAD_THRESHOLD {
                editor.defer_large_document_load(markdown, None, cx);
                if mark_dirty {
                    editor.mark_dirty(cx);
                }
            } else {
                editor.replace_document_from_markdown(markdown, None, cx);
                if mark_dirty {
                    editor.mark_dirty(cx);
                }
            }
        });
        window.activate_window();
        cx.notify();
    }

    /// 关闭指定下标的标签（带未保存检查；最后一个标签关闭时关闭窗口）。
    pub(crate) fn request_close_tab_index(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.tabs.len() || self.modal_confirm_open(cx) {
            return;
        }
        let is_dirty = self.tabs[index].read_with(cx, |editor, _| editor.document_dirty);
        if is_dirty {
            // 脏标签先切到前台，让用户看清确认框对应的是哪份文档。
            if self.active != index {
                self.set_active_tab(index, window, cx);
            }
            let target = self.tabs[index].clone();
            target.update(cx, |editor, cx| {
                editor.on_window_should_close(window, cx);
            });
            cx.notify();
            return;
        }
        self.remove_tab_at(index, cx);
    }

    /// 关闭当前激活标签（文件菜单「关闭标签页」与快捷键入口）。
    pub(crate) fn request_close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_close_tab_index(self.active, window, cx);
    }

    /// 按子实体引用请求关闭所属标签（由子实体延迟调用，不在子实体借用栈内执行）。
    pub(crate) fn request_close_tab_entity(
        &mut self,
        target: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tab_index_of(target) {
            self.request_close_tab_index(index, window, cx);
        }
    }

    /// 立即移除指定实体对应的标签（用户已确认放弃或保存成功，不再弹确认框）。
    fn remove_tab_entity(&mut self, target: &Entity<Editor>, cx: &mut Context<Self>) {
        if let Some(index) = self.tab_index_of(target) {
            self.remove_tab_at(index, cx);
        }
    }

    fn remove_tab_at(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(index);
        self.tab_subscriptions.remove(index);

        // 被移除标签上可能还挂着草稿防抖任务：等当前子实体借用释放后再取消并清理草稿。
        cx.defer(move |app| {
            removed.update(app, |editor, cx| {
                editor.cancel_draft_save();
                editor.clear_draft(cx);
            });
        });

        if self.tabs.is_empty() {
            if let Some(root) = self.workspace_root.clone() {
                // 工作区窗口即使关闭了最后一个文档标签，也保留文件树和窗口；
                // 空白标签承接后续的新建/打开操作。
                self.active = 0;
                let editor =
                    self.push_child_editor(cx, |cx| Editor::from_markdown(cx, String::new(), None));
                let is_open = self.workspace_is_open;
                let panel_section = self.workspace_panel_section;
                editor.update(cx, |editor, cx| {
                    editor.workspace.panel_section = panel_section;
                    editor.apply_window_workspace(Some(root), is_open, cx);
                });
                let window_handle = self.window_handle;
                cx.defer(move |app| {
                    editor.update(app, |editor, cx| {
                        editor.prepare_tab_activate_focus_only(cx);
                        cx.notify();
                    });
                    let _ = window_handle.update(app, |_root, window, _app| {
                        window.set_window_edited(false);
                        window.activate_window();
                    });
                });
                cx.notify();
                return;
            }
            let window_handle = self.window_handle;
            cx.defer(move |app| {
                let _ = window_handle.update(app, |_root, window, _app| {
                    window.remove_window();
                });
            });
            cx.notify();
            return;
        }

        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }

        let active = self.tabs[self.active].clone();
        let window_handle = self.window_handle;
        cx.defer(move |app| {
            let is_dirty = active.read_with(app, |editor, _| editor.document_dirty);
            active.update(app, |editor, cx| {
                editor.prepare_tab_activate_focus_only(cx);
                cx.notify();
            });
            let _ = window_handle.update(app, |_root, window, _app| {
                window.set_window_edited(is_dirty);
            });
            if app.has_global::<crate::app_menu::PendingApplicationQuit>() {
                crate::app_menu::resume_pending_application_quit_app(app);
            }
        });
        cx.notify();
    }

    /// 下一个标签（循环回绕）。
    pub(crate) fn select_next_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || self.modal_confirm_open(cx) {
            return;
        }
        let next = (self.active + 1) % self.tabs.len();
        self.set_active_tab(next, window, cx);
    }

    /// 上一个标签（循环回绕）。
    pub(crate) fn select_previous_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || self.modal_confirm_open(cx) {
            return;
        }
        let previous = (self.active + self.tabs.len() - 1) % self.tabs.len();
        self.set_active_tab(previous, window, cx);
    }

    fn on_select_next_tab_action(
        &mut self,
        _: &crate::components::SelectNextTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_next_tab(window, cx);
    }

    fn on_select_previous_tab_action(
        &mut self,
        _: &crate::components::SelectPreviousTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_previous_tab(window, cx);
    }

    /// 窗口级关闭守卫：依次找出仍有未保存修改的标签，逐个弹确认框。
    ///
    /// 干净或已无待确认修改时返回 true 放行关窗；有脏标签时先切到该标签并弹框，返回 false。
    pub(crate) fn on_window_should_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.tabs.is_empty() {
            return true;
        }
        if self
            .tabs
            .iter()
            .any(|editor| editor.read_with(cx, |editor, _| editor.show_unsaved_changes_dialog))
        {
            return false;
        }
        let first_dirty = self.tabs.iter().position(|editor| {
            editor.read_with(cx, |editor, _| {
                editor.document_dirty && !editor.pending_close_after_save
            })
        });
        let Some(index) = first_dirty else {
            return true;
        };
        if self.active != index {
            self.set_active_tab(index, window, cx);
        }
        let target = self.tabs[index].clone();
        target.update(cx, |editor, cx| {
            editor.on_window_should_close(window, cx);
        });
        cx.notify();
        false
    }

    /// 把指定标签连同编辑器状态（块树、撤销栈、光标、脏标记）迁移到独立新窗口。
    pub(crate) fn detach_tab_to_new_window(
        &mut self,
        index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
        self.detach_tab_to_new_window_at(index, None, _window, cx);
        #[cfg(any(feature = "tui", target_os = "android"))]
        self.detach_tab_to_new_window_inner(index, None, _window, cx);
    }

    /// 同 `detach_tab_to_new_window`，但允许指定新窗口的屏幕左上角（拖拽拆出时使用）。
    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    pub(crate) fn detach_tab_to_new_window_at(
        &mut self,
        index: usize,
        preferred_origin: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = window;
        self.detach_tab_to_new_window_inner(index, preferred_origin, window, cx);
    }

    fn detach_tab_to_new_window_inner(
        &mut self,
        index: usize,
        preferred_origin: Option<Point<Pixels>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::config::EditorSettings::multi_tab_enabled(cx)
            || self.tabs.len() < 2
            || self.modal_confirm_open(cx)
            || index >= self.tabs.len()
        {
            return;
        }
        // 与打开文件共用单实例规则：同文件已在别处打开时只激活它，不拆出第二个窗口。
        #[cfg(all(
            not(feature = "tui"),
            not(target_os = "android"),
            not(target_family = "wasm")
        ))]
        {
            let dragged = self.tabs[index].clone();
            let path = dragged.read_with(cx, |editor, _| editor.file_path.clone());
            if let Some(path) = path
                && let Some((existing_window, existing_entity)) =
                    crate::app_menu::find_open_document_readonly(
                        cx,
                        &path,
                        Some(self.window_handle),
                        Some(dragged.entity_id()),
                    )
            {
                self.activate_existing_document_for_tab(
                    index,
                    existing_window,
                    existing_entity,
                    cx,
                );
                return;
            }
        }
        let editor = self.tabs.remove(index);
        self.tab_subscriptions.remove(index);
        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        let active = self.tabs[self.active].clone();
        let source_handle = self.window_handle;
        let is_dirty = active.read_with(cx, |editor, _| editor.document_dirty);
        cx.defer(move |app| {
            active.update(app, |editor, cx| {
                editor.prepare_tab_activate_focus_only(cx);
                cx.notify();
            });
            let _ = source_handle.update(app, |_root, window, _app| {
                window.set_window_edited(is_dirty);
            });
        });
        cx.notify();

        let bounds = match preferred_origin {
            Some(origin) => Bounds {
                origin,
                size: size(px(1080.), px(720.)),
            },
            None => Bounds::centered(None, size(px(1080.), px(720.)), cx),
        };
        let handle = cx
            .open_window(
                crate::app_menu::rumark_window_options(bounds),
                move |window, cx| {
                    let window_handle = window.window_handle();
                    cx.new(move |cx| EditorTabs::from_editor(window_handle, editor, cx))
                },
            )
            .unwrap();
        let _ = handle.update(cx, |tabs, window, cx| {
            window.activate_window();
            tabs.force_install_close_guard(window, cx);
            tabs.active_editor_entity().update(cx, |editor, cx| {
                editor.prepare_tab_activate_focus_only(cx);
                cx.notify();
            });
        });
    }

    /// 把当前窗口的全部标签迁移进目标窗口并关闭当前窗口。
    pub(crate) fn merge_into_window(
        &mut self,
        target: WindowHandle<EditorTabs>,
        cx: &mut Context<Self>,
    ) {
        if !crate::config::EditorSettings::multi_tab_enabled(cx)
            || AnyWindowHandle::from(target) == self.window_handle
            || self.modal_confirm_open(cx)
        {
            return;
        }
        let target_blocked = target
            .read_with(cx, |tabs, _| tabs.modal_confirm_open(cx))
            .unwrap_or(true);
        if target_blocked {
            return;
        }
        // 与打开文件保持同一单实例规则：目标窗口已打开的同路径标签不再重复迁入；
        // 若源标签有未保存修改则留在源窗口，避免静默丢弃。
        let target_paths: Vec<PathBuf> = target
            .read_with(cx, |tabs, _| tabs.all_editor_entities())
            .unwrap_or_default()
            .iter()
            .filter_map(|editor| editor.read_with(cx, |e, _| e.file_path.clone()))
            .collect();
        let mut editors_to_adopt = Vec::new();
        let mut kept_indices = Vec::new();
        for (index, editor) in self.tabs.iter().enumerate() {
            let path = editor.read_with(cx, |e, _| e.file_path.clone());
            let duplicate = path
                .as_ref()
                .is_some_and(|path| target_paths.contains(path));
            if duplicate && !editor.read_with(cx, |e, _| e.document_dirty) {
                continue;
            }
            if duplicate {
                kept_indices.push(index);
            } else {
                editors_to_adopt.push(editor.clone());
            }
        }
        let active_editor = self.tabs[self.active].clone();
        let active_path = active_editor.read_with(cx, |e, _| e.file_path.clone());
        let merged = target
            .update(cx, |target_tabs, window, cx| {
                if target_tabs.modal_confirm_open(cx) {
                    return false;
                }
                // 工作区是窗口级概念，合并只迁移标签，目标窗口的工作区保持不变。
                for editor in editors_to_adopt.clone() {
                    target_tabs.adopt_editor(editor, cx);
                }
                let activate = editors_to_adopt
                    .iter()
                    .find(|editor| editor.entity_id() == active_editor.entity_id())
                    .cloned()
                    .or_else(|| {
                        active_path.as_ref().and_then(|path| {
                            target_tabs
                                .all_editor_entities()
                                .into_iter()
                                .find(|editor| {
                                    editor.read_with(cx, |e, _| e.file_path.as_ref() == Some(path))
                                })
                        })
                    });
                if let Some(activate) = activate
                    && let Some(index) = target_tabs.tab_index_of(&activate)
                {
                    target_tabs.set_active_tab(index, window, cx);
                }
                window.activate_window();
                true
            })
            .unwrap_or(false);
        if !merged {
            return;
        }
        if !kept_indices.is_empty() {
            let subscriptions = std::mem::take(&mut self.tab_subscriptions);
            let mut remaining_tabs = Vec::new();
            let mut remaining_subscriptions = Vec::new();
            for (index, subscription) in subscriptions.into_iter().enumerate() {
                if kept_indices.contains(&index) {
                    remaining_tabs.push(self.tabs[index].clone());
                    remaining_subscriptions.push(subscription);
                }
            }
            self.tabs = remaining_tabs;
            self.tab_subscriptions = remaining_subscriptions;
            self.active = 0;
            cx.notify();
            return;
        }
        // 源窗口释放旧标签的订阅，放一个干净空白标签占位，等下一帧移除窗口，
        // 避免关闭守卫把已经迁移过去的脏标签再弹一次保存确认。
        self.tabs.clear();
        self.tab_subscriptions.clear();
        self.active = 0;
        self.push_child_editor(cx, |cx| Editor::from_markdown(cx, String::new(), None));
        let source_handle = self.window_handle;
        cx.defer(move |app| {
            let _ = source_handle.update(app, |_root, window, _app| window.remove_window());
        });
        cx.notify();
    }

    /// 建窗后立即安装窗口级关闭守卫（不必等首帧 render）。
    pub(crate) fn force_install_close_guard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.install_window_close_guard(window, cx);
        #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
        tab_drag::note_window_bounds(window.window_handle(), window.bounds(), cx);
    }

    fn install_window_close_guard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_guard_installed {
            return;
        }
        let host = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            host.update(cx, |host, cx| host.on_window_should_close(window, cx))
                .unwrap_or(true)
        });
        let handle = window.window_handle();
        crate::editor::window_order::WindowActivationOrder::note(handle, cx);
        cx.observe_window_activation(window, move |_this, window, cx| {
            let active = window.window_handle();
            if cx.active_window() == Some(active) {
                crate::editor::window_order::WindowActivationOrder::note(active, cx);
            }
        })
        .detach();
        self.close_guard_installed = true;
    }
}

impl Render for EditorTabs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.install_window_close_guard(window, cx);
        if self.active >= self.tabs.len() && !self.tabs.is_empty() {
            self.active = self.tabs.len() - 1;
        }
        let theme = rgpui::Theme::global(cx).clone();
        let content: AnyElement = match self.tabs.get(self.active) {
            Some(editor) => div()
                .w_full()
                .flex_1()
                .min_h(px(0.0))
                .min_w(px(0.0))
                .child(editor.clone())
                .into_any_element(),
            None => div()
                .w_full()
                .flex_1()
                .bg(theme.background)
                .into_any_element(),
        };
        #[allow(unused_mut)]
        let mut root = div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(content)
            .on_action(cx.listener(Self::on_select_next_tab_action))
            .on_action(cx.listener(Self::on_select_previous_tab_action));

        // 拖拽时框架因 SetCapture 把鼠标事件持续派发给源窗口；通过零尺寸桥接元素
        // 在 paint 阶段注册窗口级 Capture 监听器，目标窗口只负责按全局状态绘制高亮。
        #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
        {
            tab_drag::note_window_bounds(window.window_handle(), window.bounds(), cx);
            root = root.child(tab_drag::TabDragMouseBridge::new(cx.weak_entity()));
        }

        #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
        {
            let handle = window.window_handle();
            if tab_drag::is_merge_target(handle, cx) || tab_drag::is_detach_source(handle, cx) {
                root = root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border(px(2.0))
                        .border_color(theme.accent),
                );
            }
            if let Some(badge) = tab_drag::render_drop_badge(handle, cx) {
                root = root.child(badge);
            }
        }
        root
    }
}

impl Editor {
    pub(super) fn defer_host_select_sidebar_panel(
        &self,
        panel: WorkspacePanelSection,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.tabs_host.as_ref().and_then(|host| host.upgrade()) else {
            return;
        };
        let window_handle = window.window_handle();
        cx.defer(move |app| {
            let _ = window_handle.update(app, |_root, window, app| {
                host.update(app, |host, cx| host.select_sidebar_panel(panel, window, cx));
            });
        });
    }

    /// 多标签下请求关闭本标签：延迟出当前子实体借用栈后再交给宿主处理。
    pub(crate) fn defer_request_close_tab(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(host) = self.tabs_host.as_ref().and_then(|host| host.upgrade()) else {
            return;
        };
        let target = cx.entity();
        let window_handle = window.window_handle();
        cx.defer(move |app| {
            let _ = window_handle.update(app, |_root, window, app| {
                host.update(app, |host, cx| {
                    host.request_close_tab_entity(&target, window, cx);
                });
            });
        });
    }

    /// 多标签下请求宿主切换侧栏（有文件夹工作区显示文件树，否则显示当前文档快照）。
    pub(crate) fn defer_host_toggle_workspace(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(host) = self.tabs_host.as_ref().and_then(|host| host.upgrade()) else {
            return;
        };
        let window_handle = window.window_handle();
        cx.defer(move |app| {
            let _ = window_handle.update(app, |_root, window, app| {
                host.update(app, |host, cx| {
                    host.toggle_workspace_sidebar(window, cx);
                });
            });
        });
    }

    /// 延迟请求宿主在当前窗口按标签策略打开本地文件（避免在子实体借用栈内重入子实体）。
    pub(crate) fn defer_host_open_path(
        &self,
        path: PathBuf,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.defer_host_open_path_with_reveal(path, None, window, cx);
    }

    /// 同 `defer_host_open_path`，支持双向链接/搜索跳转携带待定位片段。
    pub(super) fn defer_host_open_path_with_reveal(
        &self,
        path: PathBuf,
        reveal: Option<PendingReveal>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.tabs_host.as_ref().and_then(|host| host.upgrade()) else {
            return;
        };
        let window_handle = window.window_handle();
        cx.defer(move |app| {
            let _ = window_handle.update(app, |_root, window, app| {
                host.update(app, |host, cx| {
                    host.open_path_in_tab_with_reveal(path, reveal, window, cx);
                });
            });
        });
    }

    /// 切换走时的清理：收起属于旧标签的标题栏菜单和临时弹层，避免悬挂在新标签上。
    pub(crate) fn prepare_tab_deactivate(&mut self, cx: &mut Context<Self>) {
        self.titlebar_menu_subscription = None;
        self.titlebar_menu_popup = None;
        self.titlebar_menu_open = None;
        self.dismiss_contextual_overlays(cx);
    }

    /// 切换过来时恢复窗口标题、脏标记、菜单勾选与块焦点。
    pub(crate) fn prepare_tab_activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_window_title_refresh = true;
        window.set_window_edited(self.document_dirty);
        self.prepare_tab_activate_focus_only(cx);
        self.sync_view_menu(cx);
        cx.notify();
    }

    fn prepare_tab_activate_focus_only(&mut self, cx: &mut Context<Self>) {
        if self.pending_focus.is_none() {
            self.pending_focus = self
                .active_entity_id
                .filter(|id| self.focusable_entity_by_id(*id).is_some())
                .or_else(|| self.first_focusable_entity_id(cx));
        }
        self.pending_scroll_active_block_into_view = true;
    }
}

/// 生成标签栏显示文本：未命名用固定占位文案，重名文件追加父目录名以便区分。
fn tab_labels(paths: &[Option<PathBuf>], untitled: &str) -> Vec<String> {
    let base_names: Vec<String> = paths
        .iter()
        .map(|path| {
            path.as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| untitled.to_string())
        })
        .collect();
    let mut result = base_names.clone();
    for (index, path) in paths.iter().enumerate() {
        let Some(path) = path else { continue };
        let duplicated = base_names
            .iter()
            .enumerate()
            .any(|(other, name)| other != index && *name == base_names[index]);
        if !duplicated {
            continue;
        }
        if let Some(folder) = path.parent().and_then(Path::file_name) {
            let folder = folder.to_string_lossy();
            if !folder.is_empty() {
                result[index] = format!("{} ({})", base_names[index], folder);
            }
        }
    }
    result
}

/// 构建当前窗口的标签栏（挂载在子编辑器标题栏下方、正文上方）。
pub(crate) fn render_tab_strip(
    host: &Entity<EditorTabs>,
    active_child: &Editor,
    theme: &rgpui::Theme,
    i18n: &I18nSnapshot,
    cx: &App,
) -> AnyElement {
    let d = &ThemeDimensions::DEFAULT;
    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    let (motion_seq, motion_offsets, adopted_entities, source_window, source_tab_count) = {
        let tabs = host.read(cx);
        (
            tabs.tab_motion.seq,
            tabs.tab_motion.offsets.clone(),
            tabs.adopted_entities.clone(),
            tabs.window_handle,
            tabs.tabs.len(),
        )
    };
    let (active, labels, dirty_flags, _tab_ids, _tab_paths, scroll_handle) = {
        let tabs = host.read(cx);
        // 本函数在激活子编辑器的 render 内调用，子实体此刻已被可变借用，绝不能对 active 再 read。
        let active_index = tabs.active;
        let paths: Vec<Option<PathBuf>> = tabs
            .tabs
            .iter()
            .enumerate()
            .map(|(index, editor)| {
                if index == active_index {
                    active_child.file_path.clone()
                } else {
                    editor.read_with(cx, |editor, _| editor.file_path.clone())
                }
            })
            .collect();
        let labels = tab_labels(&paths, &i18n.t("mobile_untitled", &[]));
        let dirty_flags = tabs
            .tabs
            .iter()
            .enumerate()
            .map(|(index, editor)| {
                if index == active_index {
                    active_child.document_dirty
                } else {
                    editor.read_with(cx, |editor, _| editor.document_dirty)
                }
            })
            .collect::<Vec<_>>();
        let tab_ids: Vec<EntityId> = tabs.tabs.iter().map(|editor| editor.entity_id()).collect();
        (
            active_index,
            labels,
            dirty_flags,
            tab_ids,
            paths,
            tabs.tab_scroll.clone(),
        )
    };

    let is_tui = cfg!(feature = "tui");
    let (cell_w, cell_h) = crate::theme::tui_cell_size();
    let tab_items: Vec<AnyElement> = labels
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            let is_active = index == active;
            let is_dirty = dirty_flags[index];
            let host_select = host.clone();
            let host_close = host.clone();
            let host_middle_close = host.clone();
            #[cfg(any(feature = "tui", target_os = "android"))]
            let host_drop = host.clone();
            let fg = if is_active {
                theme.foreground
            } else {
                theme.muted_foreground
            };

            let tab_div = div()
                .id(("editor-tab", index))
                .debug_selector(move || format!("editor-tab-{index}"))
                .h_full()
                .max_w(px(230.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(if is_tui { 0.0 } else { 6.0 }))
                .pl(px(if is_tui { cell_w } else { 10.0 }))
                .pr(px(if is_tui { 0.0 } else { 6.0 }))
                .cursor_pointer()
                .bg(if is_active {
                    theme.background
                } else {
                    theme.title_bar
                })
                .text_color(fg)
                .border_r(px(1.0))
                .border_color(theme.border)
                // TUI 字符网格里 3px 指示条无法落到字符格内，省略以免标签内文字错格。
                .when(!is_tui, |this| {
                    this.child(
                        div()
                            .w(px(3.0))
                            .h(px(14.0))
                            .flex_shrink_0()
                            .rounded(px(2.0))
                            .bg(if is_active {
                                theme.accent
                            } else {
                                theme.title_bar
                            }),
                    )
                })
                .when(is_dirty, |this| {
                    this.child(div().flex_shrink_0().text_color(theme.accent).child("•"))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .child(label.clone()),
                )
                .child(
                    div()
                        .id(("editor-tab-close", index))
                        .debug_selector(move || format!("editor-tab-close-{index}"))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .text_size(px(13.0))
                        .text_color(theme.muted_foreground)
                        // TUI：关闭按钮占满整行高、右对齐占两格，命中区完整覆盖 × 所在
                        // 字符格（终端鼠标按字符格派发），否则点 × 会落到父标签上只切换不关闭。
                        .when(is_tui, |this| {
                            this.w(px(cell_w * 2.0)).h(px(cell_h)).justify_end()
                        })
                        .when(!is_tui, |this| {
                            this.w(px(18.0))
                                .h(px(18.0))
                                .justify_center()
                                .rounded(px(4.0))
                        })
                        .child("×")
                        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                            cx.stop_propagation();
                            host_close.update(cx, |host, cx| {
                                host.request_close_tab_index(index, window, cx);
                            });
                        }),
                )
                // 桌面端用 on_click 切换标签：按下时立刻切会触发整帧重绘，
                // 打断从非激活标签起拖的拖拽会话；点击（未拖动）才切换。
                .when(cfg!(any(feature = "tui", target_os = "android")), |this| {
                    let host = host_select.clone();
                    this.on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                        host.update(cx, |host, cx| {
                            host.set_active_tab(index, window, cx);
                        });
                    })
                })
                .on_mouse_down(MouseButton::Middle, move |_event, window, cx| {
                    cx.stop_propagation();
                    host_middle_close.update(cx, |host, cx| {
                        host.request_close_tab_index(index, window, cx);
                    });
                });

            #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
            {
                let accent = theme.accent;
                let host_click = host_select.clone();
                let tab_div = tab_div
                    .on_click(move |_event, window, cx| {
                        host_click.update(cx, |host, cx| {
                            host.set_active_tab(index, window, cx);
                        });
                    })
                    .on_drag(
                        TabDragPayload {
                            source: source_window,
                            index,
                            label: label.clone(),
                            path: _tab_paths.get(index).cloned().flatten(),
                        },
                        move |payload, _, window, cx| {
                            tab_drag::begin_tab_drag(payload.clone(), source_tab_count, window, cx)
                        },
                    )
                    .drag_over::<TabDragPayload>(move |style, _, _, cx| {
                        tab_drag::note_hovered_tab(index, cx);
                        style.border_color(accent)
                    });
                let shift = motion_offsets
                    .iter()
                    .find(|(candidate, _)| *candidate == _tab_ids[index])
                    .map(|(_, offset)| *offset)
                    .unwrap_or(0.0);
                let adopted = adopted_entities
                    .iter()
                    .find(|(candidate, _)| *candidate == _tab_ids[index])
                    .map(|(_, seq)| *seq);
                if shift.abs() > 0.5 {
                    tab_div
                        .with_animation(
                            format!("tab-reorder-{motion_seq}-{index}"),
                            Animation::new(std::time::Duration::from_millis(140))
                                .with_easing(ease_out_cubic),
                            move |this, delta| this.left(px(shift * (1.0 - delta))),
                        )
                        .into_any_element()
                } else if let Some(adopt_seq) = adopted {
                    tab_div
                        .with_animation(
                            format!("tab-adopt-{adopt_seq}-{index}"),
                            Animation::new(std::time::Duration::from_millis(180))
                                .with_easing(ease_out_cubic),
                            |this, delta| this.opacity(delta).top(px(-6.0 * (1.0 - delta))),
                        )
                        .into_any_element()
                } else {
                    tab_div.into_any_element()
                }
            }
            #[cfg(any(feature = "tui", target_os = "android"))]
            {
                tab_div
                    .on_drag(index, |_, _, _, cx| cx.new(|_| Empty))
                    .on_drop(move |from: &usize, _window, cx| {
                        host_drop.update(cx, |host, cx| host.move_tab(*from, index, cx));
                    })
                    .into_any_element()
            }
        })
        .collect();

    let host_new = host.clone();
    // TUI 字符网格：标签条高度必须恰好是一个字符格，否则正文整体错位。
    let bar_height = if cfg!(feature = "tui") {
        crate::theme::tui_cell_size().1
    } else {
        TAB_BAR_HEIGHT
    };
    div()
        .id("editor-tab-strip")
        .debug_selector(|| "editor-tab-strip".to_string())
        .w_full()
        .h(px(bar_height))
        .flex_shrink_0()
        .flex()
        .items_stretch()
        .bg(theme.title_bar)
        .when(!cfg!(feature = "tui"), |this| {
            this.border_b(px(1.0)).border_color(theme.border)
        })
        .child(
            div()
                .id("editor-tab-strip-scroll")
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .items_stretch()
                .overflow_x_scroll()
                .track_scroll(&scroll_handle)
                .children(tab_items),
        )
        .when(
            crate::config::EditorSettings::multi_tab_enabled(cx),
            |this| {
                this.child(
                    div()
                        .id("editor-tab-new")
                        .w(px(bar_height))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(d.titlebar_menu_text_size + 3.0))
                        .text_color(theme.muted_foreground)
                        .child("+")
                        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
                            cx.stop_propagation();
                            host_new.update(cx, |host, cx| {
                                host.add_blank_tab(window, cx);
                            });
                        }),
                )
            },
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{EditorTabs, tab_labels};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use rgpui::{AnyWindowHandle, ClickEvent, TestAppContext, WindowExt as _, WindowHandle};

    use crate::app_menu::open_editor_window;
    use crate::components::{CloseWindow, NewDocument, SelectNextTab, SelectPreviousTab};

    fn init_tabs_test_app(cx: &mut TestAppContext) {
        super::super::tests::init_editor_test_app(cx);
    }

    fn active_tabs_handle(cx: &mut TestAppContext) -> WindowHandle<EditorTabs> {
        cx.update(|cx| {
            cx.active_window()
                .expect("window should be active")
                .downcast::<EditorTabs>()
                .expect("root view should be EditorTabs")
        })
    }

    fn temp_tab_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rumark-tabs-{name}-{}-{nanos}.md",
            std::process::id()
        ))
    }

    fn write_temp_markdown(path: &Path, content: &str) {
        fs::write(path, content).expect("write temp markdown");
    }

    fn cleanup_temp_file(path: &Path) {
        let _ = crate::config::remove_recent_file(path);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn tab_labels_disambiguate_duplicate_filenames_with_parent_folder() {
        let paths = vec![
            Some(PathBuf::from("a/notes.md")),
            Some(PathBuf::from("b/notes.md")),
            Some(PathBuf::from("b/other.md")),
            None,
        ];
        let labels = tab_labels(&paths, "未命名");
        assert_eq!(
            labels,
            vec![
                "notes.md (a)".to_string(),
                "notes.md (b)".to_string(),
                "other.md".to_string(),
                "未命名".to_string(),
            ]
        );
    }

    #[test]
    fn tab_labels_keep_single_untitled_plain() {
        let labels = tab_labels(&[None, Some(PathBuf::from("x.md"))], "Untitled");
        assert_eq!(labels, vec!["Untitled".to_string(), "x.md".to_string()]);
    }

    #[rgpui::test]
    async fn multitab_new_and_switch_tabs_preserve_entities_and_content(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "first doc".to_string(), None));
        cx.run_until_parked();
        let tabs_handle = active_tabs_handle(cx);

        let (first_entity, first_id) = tabs_handle
            .read_with(cx, |tabs, _| {
                let entity = tabs.active_editor_entity();
                let id = entity.entity_id();
                (entity, id)
            })
            .unwrap();

        // 新建标签动作：在当前窗口追加一个空白标签并切过去。
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        tabs_handle
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 2);
                assert_eq!(tabs.active_index(), 1);
                assert_ne!(tabs.active_editor_entity(), first_entity);
            })
            .unwrap();

        // 上一个标签：切回原标签，实体与文档内容保持不变。
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&SelectPreviousTab, cx));
        cx.run_until_parked();
        let active = tabs_handle
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        assert_eq!(active.entity_id(), first_id);
        active.read_with(cx, |editor, cx| {
            assert_eq!(editor.current_document_source(cx), "first doc");
        });

        // 下一个标签再循环一次回到起点（回绕）。
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&SelectNextTab, cx));
        cx.run_until_parked();
        tabs_handle
            .update(cx, |tabs, window, cx| tabs.select_next_tab(window, cx))
            .unwrap();
        tabs_handle
            .read_with(cx, |tabs, _| assert_eq!(tabs.active_index(), 0))
            .unwrap();
    }

    #[rgpui::test]
    async fn multitab_open_path_deduplicates_and_reuses_blank_tab(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, String::new(), None));
        cx.run_until_parked();
        let tabs_handle = active_tabs_handle(cx);

        let path_a = temp_tab_path("dedup-a");
        let path_b = temp_tab_path("dedup-b");
        write_temp_markdown(&path_a, "alpha body");
        write_temp_markdown(&path_b, "beta body");

        // 1) 当前是空白标签：就地复用，标签数不变。
        tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.open_path_in_tab(path_a.clone(), window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        tabs_handle
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();

        // 2) 同路径再次打开：不重复加标签，直接停留在该标签。
        tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.open_path_in_tab(path_a.clone(), window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        tabs_handle
            .update(cx, |tabs, _window, cx| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(
                    tabs.active_editor_entity()
                        .read_with(cx, |e, _| e.file_path.clone()),
                    Some(path_a.clone())
                );
            })
            .unwrap();

        // 3) 新路径：新开一个标签。
        tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.open_path_in_tab(path_b.clone(), window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        tabs_handle
            .update(cx, |tabs, _window, cx| {
                assert_eq!(tabs.tab_count(), 2);
                assert_eq!(tabs.active_index(), 1);
                let active = tabs.active_editor_entity();
                assert_eq!(
                    active.read_with(cx, |e, _| e.file_path.clone()),
                    Some(path_b.clone())
                );
                assert_eq!(
                    active.read_with(cx, |e, cx| e.current_document_source(cx)),
                    "beta body"
                );
            })
            .unwrap();

        // 4) 切回已打开的 path_a：active 回到 0，总标签数仍是 2。
        tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.open_path_in_tab(path_a.clone(), window, cx);
            })
            .unwrap();
        tabs_handle
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 2);
                assert_eq!(tabs.active_index(), 0);
            })
            .unwrap();

        cleanup_temp_file(&path_a);
        cleanup_temp_file(&path_b);
    }

    #[rgpui::test]
    async fn multitab_close_window_action_closes_tabs_until_last_then_window(
        cx: &mut TestAppContext,
    ) {
        init_tabs_test_app(cx);
        let editor_handle = cx.update(|cx| open_editor_window(cx, "tab one".to_string(), None));
        cx.run_until_parked();
        let window_id = editor_handle.window_id();
        let tabs_handle = active_tabs_handle(cx);

        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        tabs_handle
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 2))
            .unwrap();

        // 第一次关闭：只关掉当前标签，窗口保留。
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&CloseWindow, cx));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        assert_eq!(
            cx.update(|cx| cx.active_window().map(|w| w.window_id())),
            Some(window_id)
        );
        tabs_handle
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(tabs.active_index(), 0);
            })
            .unwrap();

        // 第二次关闭最后一标签：窗口关闭。
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&CloseWindow, cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
    }

    #[rgpui::test]
    async fn multitab_dirty_tab_close_prompts_then_discard_removes_only_that_tab(
        cx: &mut TestAppContext,
    ) {
        init_tabs_test_app(cx);
        let editor_handle = cx.update(|cx| open_editor_window(cx, "keep me".to_string(), None));
        cx.run_until_parked();
        let tabs_handle = active_tabs_handle(cx);

        tabs_handle
            .update(cx, |tabs, window, cx| tabs.add_blank_tab(window, cx))
            .unwrap();
        let dirty_entity = tabs_handle
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        dirty_entity.update(cx, |editor, cx| editor.mark_dirty(cx));

        // 请求关闭脏标签：不切窗口，弹未保存确认框，标签数不变。
        tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.request_close_active_tab(window, cx)
            })
            .unwrap();
        assert!(dirty_entity.read_with(cx, |e, _| e.show_unsaved_changes_dialog));
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);

        // 取消关闭：保留标签并关掉对话框。
        editor_handle
            .update(cx, |editor, window, cx| {
                editor.on_cancel_close_dialog(&ClickEvent::default(), window, cx);
            })
            .unwrap();
        assert!(!dirty_entity.read_with(cx, |e, _| e.show_unsaved_changes_dialog));

        // 再次请求关闭并放弃：只移除该脏标签，另一个标签和窗口保留，且框架对话框层已关闭。
        tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.request_close_active_tab(window, cx)
            })
            .unwrap();
        editor_handle
            .update(cx, |editor, window, cx| {
                editor.on_discard_and_close(&ClickEvent::default(), window, cx);
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        tabs_handle
            .update(cx, |tabs, _window, cx| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(tabs.active_index(), 0);
                let remaining = tabs.active_editor_entity();
                assert_ne!(remaining, dirty_entity);
                assert_eq!(
                    remaining.read_with(cx, |e, cx| e.current_document_source(cx)),
                    "keep me"
                );
            })
            .unwrap();
        editor_handle
            .update(cx, |_editor, window, cx| {
                assert!(!window.has_active_dialog(cx));
            })
            .unwrap();
    }

    #[rgpui::test]
    async fn multitab_window_close_guard_prompts_each_dirty_tab_in_turn(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let editor_handle = cx.update(|cx| open_editor_window(cx, "first dirty".to_string(), None));
        cx.run_until_parked();
        let tabs_handle = active_tabs_handle(cx);

        tabs_handle
            .update(cx, |tabs, window, cx| tabs.add_blank_tab(window, cx))
            .unwrap();
        // 两个标签都标脏：on_window_should_close 切到第一个脏标签（0）并只给 0 弹框。
        let (first, second) = tabs_handle
            .read_with(cx, |tabs, _| {
                (tabs.editor_at(0).unwrap(), tabs.editor_at(1).unwrap())
            })
            .unwrap();
        first.update(cx, |editor, cx| editor.mark_dirty(cx));
        second.update(cx, |editor, cx| editor.mark_dirty(cx));

        tabs_handle
            .update(cx, |tabs, window, cx| {
                assert!(!tabs.on_window_should_close(window, cx));
                assert_eq!(tabs.active_index(), 0);
            })
            .unwrap();
        assert!(first.read_with(cx, |e, _| e.show_unsaved_changes_dialog));
        assert!(!second.read_with(cx, |e, _| e.show_unsaved_changes_dialog));

        // 放弃第一个脏标签后，窗口仍未关（还有第二个脏标签）；再次守卫检查切到第二个标签弹框。
        editor_handle
            .update(cx, |editor, window, cx| {
                editor.on_discard_and_close(&ClickEvent::default(), window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        tabs_handle
            .update(cx, |tabs, window, cx| {
                assert_eq!(tabs.tab_count(), 1);
                assert!(!tabs.on_window_should_close(window, cx));
            })
            .unwrap();
        assert!(second.read_with(cx, |e, _| e.show_unsaved_changes_dialog));

        // 取消最后一个脏标签的关闭弹框，再直接关掉干净收尾（不弹框）。
        editor_handle
            .update(cx, |editor, window, cx| {
                editor.on_cancel_close_dialog(&ClickEvent::default(), window, cx);
                // 此时只剩 second 一个标签且处于激活位，editor 即 second 本身，直接改字段避免重入 update。
                editor.document_dirty = false;
            })
            .unwrap();
        tabs_handle
            .update(cx, |tabs, window, cx| {
                assert!(tabs.on_window_should_close(window, cx));
                tabs.request_close_active_tab(window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
    }

    /// 回归：多标签窗口下点击工作区文件树行，应在当前窗口新开标签载入目标文档，
    /// 且不能卡死或重入子编辑器。
    #[rgpui::test]
    async fn multitab_workspace_tree_click_opens_tab_without_freeze(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let dir = std::env::temp_dir().join(format!("rumark-tabs-ws-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create dir");
        let first = dir.join("a.md");
        let second = dir.join("b.md");
        fs::write(&first, "# A\n").expect("write a");
        fs::write(&second, "# B\n").expect("write b");

        // IDE 语义：打开文件夹才建立工作区并展开文件树。
        let _ = cx.update(|cx| crate::app_menu::open_workspace_window(cx, dir.clone()));
        cx.run_until_parked();
        // 先在空白标签载入 a.md，让后续点击 b.md 走「新开标签」而非复用空白标签。
        active_tabs_handle(cx)
            .update(cx, |tabs, window, cx| {
                tabs.open_path_in_tab(first.clone(), window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let window_handle = cx.update(|cx| cx.active_window().expect("window should be active"));
        let mut visual = rgpui::VisualTestContext::from_window(window_handle, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();

        // 行 0 是根目录，行 1、行 2 依次是 a.md、b.md。
        let row = visual.debug_bounds("ws-tree-row-2").expect("b.md 行应可见");
        visual.simulate_click(row.center(), rgpui::Modifiers::none());
        visual.run_until_parked();

        let tabs_handle = active_tabs_handle(cx);
        tabs_handle
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 2, "点击文件树应新开一个标签");
            })
            .unwrap();
        let active = tabs_handle
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        active.read_with(cx, |editor, _| {
            assert_eq!(editor.file_path.as_deref(), Some(second.as_path()));
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[rgpui::test]
    async fn toggling_sidebar_without_folder_workspace_shows_snapshots(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "# Hello\n".to_string(), None));
        cx.run_until_parked();
        let tabs_handle = active_tabs_handle(cx);

        tabs_handle
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.locked_workspace_root(), None);
                assert!(!tabs.is_workspace_open());
            })
            .unwrap();
        tabs_handle
            .update(cx, |tabs, window, cx| {
                tabs.toggle_workspace_sidebar(window, cx)
            })
            .unwrap();
        tabs_handle
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.locked_workspace_root(), None);
                assert!(tabs.is_workspace_open(), "无文件夹时侧栏应展开显示快照");
            })
            .unwrap();
        let active = tabs_handle
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        active.read_with(cx, |editor, _| {
            assert!(editor.workspace.is_open);
            assert_eq!(editor.workspace.root, None);
        });
    }

    // TUI 单窗口下不再另开窗口（改为当前窗口内标签打开），仅桌面端保留该语义。
    #[cfg(not(feature = "tui"))]
    #[rgpui::test]
    async fn disabling_multi_tab_opens_new_window_instead_of_tab(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "first doc".to_string(), None));
        cx.run_until_parked();
        cx.update(|cx| {
            crate::config::EditorSettings::set_multi_tab_enabled_for_test(cx, false);
        });

        let first_tabs = active_tabs_handle(cx);
        let path = temp_tab_path("single-window");
        write_temp_markdown(&path, "second doc");
        first_tabs
            .update(cx, |tabs, window, cx| {
                tabs.open_path_in_tab(path.clone(), window, cx);
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2, "应另开一个独立窗口");
        first_tabs
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        let second_tabs = active_tabs_handle(cx);
        second_tabs
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        let active = second_tabs
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        active.read_with(cx, |editor, _| {
            assert_eq!(editor.file_path.as_deref(), Some(path.as_path()));
        });

        cleanup_temp_file(&path);
    }

    #[rgpui::test]
    async fn clicking_tab_close_button_closes_tab(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        cx.update(|cx| {
            crate::config::EditorSettings::set_multi_tab_enabled_for_test(cx, true);
        });
        let _ = cx.update(|cx| open_editor_window(cx, "first doc".to_string(), None));
        cx.run_until_parked();
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();

        let window_handle = cx.update(|cx| cx.active_window().expect("window should be active"));
        let mut visual = rgpui::VisualTestContext::from_window(window_handle, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        let selector: &'static str = Box::leak("editor-tab-close-1".to_string().into_boxed_str());
        let close = visual.debug_bounds(selector).expect("关闭按钮应可见");
        visual.simulate_click(close.center(), rgpui::Modifiers::none());
        visual.run_until_parked();

        let tabs_handle = active_tabs_handle(cx);
        tabs_handle
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 1, "点击 × 应关闭对应标签")
            })
            .unwrap();
    }

    #[cfg(feature = "tui")]
    #[rgpui::test]
    async fn tui_path_prompt_returns_entered_path(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, String::new(), None));
        cx.run_until_parked();
        let window_handle = cx.update(|cx| cx.active_window().expect("window should be active"));
        let tabs_handle = active_tabs_handle(cx);
        let (tx, rx) = futures::channel::oneshot::channel();
        tabs_handle
            .update(cx, |tabs, window, cx| {
                let editor = tabs.active_editor_entity();
                editor.update(cx, |editor, cx| {
                    editor.open_tui_paths_prompt(
                        window,
                        cx,
                        rgpui::PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: None,
                        },
                        tx,
                    );
                });
            })
            .unwrap();
        cx.run_until_parked();

        let mut visual = rgpui::VisualTestContext::from_window(window_handle, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        visual.simulate_input("cargo.toml");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();

        let picked = rx
            .await
            .expect("路径提示应返回结果")
            .expect("路径解析不应报错")
            .expect("应选中路径");
        assert_eq!(picked.len(), 1);
        assert!(picked[0].path().ends_with("cargo.toml"));
        assert!(picked[0].path().is_file());
    }

    #[rgpui::test]
    async fn detaching_tab_moves_editor_entity_to_new_window(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "first doc".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let second = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        second.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("second doc".to_string(), None, cx);
        });

        source
            .update(cx, |tabs, window, cx| {
                tabs.detach_tab_to_new_window(1, window, cx);
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(source.read_with(cx, |tabs, _| tabs.tab_count()).unwrap(), 1);
        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        let target = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .find(|window| *window != AnyWindowHandle::from(source))
                .and_then(|window| window.downcast::<EditorTabs>())
                .expect("new window should host EditorTabs")
        });
        assert_eq!(target.read_with(cx, |tabs, _| tabs.tab_count()).unwrap(), 1);
        let moved = target
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        assert_eq!(moved.entity_id(), second.entity_id());
        moved.read_with(cx, |editor, cx| {
            assert_eq!(editor.current_document_source(cx), "second doc");
        });
    }

    #[rgpui::test]
    async fn merging_window_moves_all_tabs_into_target_and_closes_source(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "alpha".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let source_entities = source
            .read_with(cx, |tabs, _| tabs.all_editor_entities())
            .unwrap();
        assert_eq!(source_entities.len(), 2);
        let _ = cx.update(|cx| open_editor_window(cx, "target".to_string(), None));
        cx.run_until_parked();
        let target = active_tabs_handle(cx);

        source
            .update(cx, |tabs, _window, cx| tabs.merge_into_window(target, cx))
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        let merged = target
            .read_with(cx, |tabs, _| tabs.all_editor_entities())
            .unwrap();
        assert_eq!(merged.len(), 3);
        for entity in &source_entities {
            assert!(
                merged
                    .iter()
                    .any(|candidate| candidate.entity_id() == entity.entity_id())
            );
        }
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn dragging_single_tab_into_another_window_merges_only_that_tab(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "source one".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let dragged = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        dragged.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("dragged doc".to_string(), None, cx);
        });

        let _ = cx.update(|cx| open_editor_window(cx, "target doc".to_string(), None));
        cx.run_until_parked();
        let target = active_tabs_handle(cx);

        source
            .update(cx, |tabs, _window, cx| {
                tabs.move_tab_to_window(1, target, cx)
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        source
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(tabs.active_index(), 0);
            })
            .unwrap();
        target
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 2);
                assert_eq!(tabs.active_editor_entity().entity_id(), dragged.entity_id());
            })
            .unwrap();
        dragged.read_with(cx, |editor, cx| {
            assert_eq!(editor.current_document_source(cx), "dragged doc");
        });
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn detaching_last_tab_from_multi_tab_window_moves_entity_to_new_window(
        cx: &mut TestAppContext,
    ) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "alpha".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let dragged = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        dragged.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("beta".to_string(), None, cx);
        });

        source
            .update(cx, |tabs, window, cx| {
                tabs.detach_tab_to_new_window_at(
                    1,
                    Some(rgpui::point(rgpui::px(320.0), rgpui::px(180.0))),
                    window,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        source
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        let target = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .find(|window| *window != AnyWindowHandle::from(source))
                .and_then(|window| window.downcast::<EditorTabs>())
                .expect("detached window should host EditorTabs")
        });
        target
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(tabs.active_editor_entity().entity_id(), dragged.entity_id());
            })
            .unwrap();
        dragged.read_with(cx, |editor, cx| {
            assert_eq!(editor.current_document_source(cx), "beta");
        });
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn dragging_tab_outside_window_detaches_on_mouse_up(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "first".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let dragged = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();

        let window_handle = cx.update(|cx| cx.active_window().expect("window should be active"));
        let mut visual = rgpui::VisualTestContext::from_window(window_handle, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();

        let selector: &'static str = Box::leak("editor-tab-1".to_string().into_boxed_str());
        let tab = visual
            .debug_bounds(selector)
            .expect("tab should be visible");
        let start = tab.center();
        let mods = rgpui::Modifiers::none();
        visual.simulate_mouse_down(start, rgpui::MouseButton::Left, mods);
        visual.simulate_mouse_move(
            rgpui::point(start.x + rgpui::px(8.0), start.y + rgpui::px(12.0)),
            rgpui::MouseButton::Left,
            mods,
        );
        visual.run_until_parked();
        assert!(
            visual.update(|_, cx| cx.has_global::<super::tab_drag::TabDragGlobal>()),
            "超过阈值后应启动标签拖拽会话"
        );

        let outside = rgpui::point(rgpui::px(4000.0), rgpui::px(4000.0));
        visual.simulate_mouse_move(outside, rgpui::MouseButton::Left, mods);
        visual.run_until_parked();
        assert_eq!(
            visual.update(|_, cx| cx.global::<super::tab_drag::TabDragGlobal>().mode),
            super::tab_drag::TabDragMode::Detach,
            "拖出窗口外应进入拆分模式"
        );

        visual.simulate_mouse_up(outside, rgpui::MouseButton::Left, mods);
        visual.run_until_parked();
        assert!(
            !visual.update(|_, cx| cx.has_global::<super::tab_drag::TabDragGlobal>()),
            "释放后应清理拖拽会话"
        );
        assert_eq!(visual.update(|_, cx| cx.windows().len()), 2);
        cx.update(|cx| {
            source
                .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
                .unwrap();
            let target = cx
                .windows()
                .into_iter()
                .find(|window| *window != AnyWindowHandle::from(source))
                .and_then(|window| window.downcast::<EditorTabs>())
                .expect("detached window should host EditorTabs");
            target
                .read_with(cx, |tabs, _| {
                    assert_eq!(tabs.active_editor_entity().entity_id(), dragged.entity_id());
                })
                .unwrap();
        });
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn dragging_tab_over_another_window_merges_on_mouse_up(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "source".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let dragged = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();

        let _ = cx.update(|cx| open_editor_window(cx, "target".to_string(), None));
        cx.run_until_parked();
        let target = active_tabs_handle(cx);
        let source_any = AnyWindowHandle::from(source);
        let target_any = AnyWindowHandle::from(target);

        // 把两个窗口在屏幕上错开，让落点判定能区分「源窗口」「目标窗口」「窗口外」。
        cx.update(|cx| {
            let _ = source.update(cx, |_, window, _| {
                window.set_position(rgpui::point(rgpui::px(0.0), rgpui::px(0.0)));
                window.refresh();
            });
            let _ = target.update(cx, |_, window, _| {
                window.set_position(rgpui::point(rgpui::px(1600.0), rgpui::px(100.0)));
                window.refresh();
            });
        });
        cx.run_until_parked();

        let mut visual = rgpui::VisualTestContext::from_window(source_any, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        let selector: &'static str = Box::leak("editor-tab-1".to_string().into_boxed_str());
        let tab = visual
            .debug_bounds(selector)
            .expect("tab should be visible");
        let start = tab.center();
        let mods = rgpui::Modifiers::none();
        visual.simulate_mouse_down(start, rgpui::MouseButton::Left, mods);
        visual.simulate_mouse_move(
            rgpui::point(start.x + rgpui::px(8.0), start.y + rgpui::px(12.0)),
            rgpui::MouseButton::Left,
            mods,
        );
        visual.run_until_parked();
        let over_target = rgpui::point(rgpui::px(1700.0), rgpui::px(260.0));
        visual.simulate_mouse_move(over_target, rgpui::MouseButton::Left, mods);
        visual.run_until_parked();
        assert_eq!(
            visual.update(|_, cx| cx.global::<super::tab_drag::TabDragGlobal>().mode),
            super::tab_drag::TabDragMode::Merge(target_any),
            "拖到另一窗口应进入合并模式"
        );

        visual.simulate_mouse_up(over_target, rgpui::MouseButton::Left, mods);
        visual.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        source
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        target
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 2);
                assert_eq!(tabs.active_editor_entity().entity_id(), dragged.entity_id());
            })
            .unwrap();
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn dragging_tab_within_window_reorders_tabs_live(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "first".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let second = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        second.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("second".to_string(), None, cx);
        });

        let window_handle = cx.update(|cx| cx.active_window().expect("window should be active"));
        let mut visual = rgpui::VisualTestContext::from_window(window_handle, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        let selector0: &'static str = Box::leak("editor-tab-0".to_string().into_boxed_str());
        let selector1: &'static str = Box::leak("editor-tab-1".to_string().into_boxed_str());
        let tab0 = visual
            .debug_bounds(selector0)
            .expect("first tab should be visible");
        let tab1 = visual
            .debug_bounds(selector1)
            .expect("second tab should be visible");
        let start = tab0.center();
        let over_second = tab1.center();
        let mods = rgpui::Modifiers::none();

        visual.simulate_mouse_down(start, rgpui::MouseButton::Left, mods);
        visual.simulate_mouse_move(
            rgpui::point(start.x + rgpui::px(8.0), start.y + rgpui::px(12.0)),
            rgpui::MouseButton::Left,
            mods,
        );
        visual.run_until_parked();
        visual.simulate_mouse_move(over_second, rgpui::MouseButton::Left, mods);
        visual.run_until_parked();
        // drag_over 在 paint 阶段写入悬停下标，再推一帧鼠标移动触发实时重排。
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.simulate_mouse_move(
            rgpui::point(over_second.x + rgpui::px(1.0), over_second.y),
            rgpui::MouseButton::Left,
            mods,
        );
        visual.run_until_parked();
        visual.simulate_mouse_up(over_second, rgpui::MouseButton::Left, mods);
        visual.run_until_parked();

        let first_after = source
            .read_with(cx, |tabs, _| tabs.editor_at(0).unwrap())
            .unwrap();
        assert_eq!(first_after.entity_id(), second.entity_id());
        first_after.read_with(cx, |editor, cx| {
            assert_eq!(editor.current_document_source(cx), "second");
        });
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn clicking_inactive_tab_switches_active(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let _ = cx.update(|cx| open_editor_window(cx, "first".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        assert_eq!(
            source.read_with(cx, |tabs, _| tabs.active_index()).unwrap(),
            1
        );

        let window_handle = cx.update(|cx| cx.active_window().expect("window should be active"));
        let mut visual = rgpui::VisualTestContext::from_window(window_handle, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        let selector: &'static str = Box::leak("editor-tab-0".to_string().into_boxed_str());
        let tab = visual
            .debug_bounds(selector)
            .expect("first tab should be visible");
        visual.simulate_click(tab.center(), rgpui::Modifiers::none());
        visual.run_until_parked();
        source
            .read_with(cx, |tabs, _| assert_eq!(tabs.active_index(), 0))
            .unwrap();
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn opening_same_file_in_another_window_activates_existing_tab(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let path = temp_tab_path("open-same-file");
        let _ = cx.update(|cx| open_editor_window(cx, "shared".to_string(), Some(path.clone())));
        cx.run_until_parked();
        let first = active_tabs_handle(cx);
        let first_entity = first
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();

        let _ = cx.update(|cx| open_editor_window(cx, "other".to_string(), None));
        cx.run_until_parked();
        let second = active_tabs_handle(cx);
        second
            .update(cx, |tabs, window, cx| {
                tabs.open_path_in_tab(path.clone(), window, cx)
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        second
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        first
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(
                    tabs.active_editor_entity().entity_id(),
                    first_entity.entity_id()
                );
            })
            .unwrap();
        cleanup_temp_file(&path);
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn dragging_tab_into_window_with_same_file_activates_existing_tab(
        cx: &mut TestAppContext,
    ) {
        init_tabs_test_app(cx);
        let path = temp_tab_path("drag-same-file");
        let _ = cx.update(|cx| open_editor_window(cx, "alpha".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let dragged = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        dragged.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("shared".to_string(), Some(path.clone()), cx);
        });

        let _ =
            cx.update(|cx| open_editor_window(cx, "shared target".to_string(), Some(path.clone())));
        cx.run_until_parked();
        let target = active_tabs_handle(cx);
        let target_entity = target
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();

        source
            .update(cx, |tabs, _, cx| tabs.move_tab_to_window(1, target, cx))
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        source
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        target
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(
                    tabs.active_editor_entity().entity_id(),
                    target_entity.entity_id()
                );
            })
            .unwrap();
        cleanup_temp_file(&path);
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn detaching_tab_when_same_file_already_open_activates_existing_window(
        cx: &mut TestAppContext,
    ) {
        init_tabs_test_app(cx);
        let path = temp_tab_path("detach-same-file");
        let _ = cx.update(|cx| open_editor_window(cx, "alpha".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let dragged = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        dragged.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("shared".to_string(), Some(path.clone()), cx);
        });

        let _ =
            cx.update(|cx| open_editor_window(cx, "shared target".to_string(), Some(path.clone())));
        cx.run_until_parked();
        let target = active_tabs_handle(cx);
        let target_entity = target
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();

        source
            .update(cx, |tabs, window, cx| {
                tabs.detach_tab_to_new_window(1, window, cx)
            })
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        source
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        target
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 1);
                assert_eq!(
                    tabs.active_editor_entity().entity_id(),
                    target_entity.entity_id()
                );
            })
            .unwrap();
        cleanup_temp_file(&path);
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn dragging_dirty_tab_with_same_file_keeps_unsaved_tab(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let path = temp_tab_path("drag-dirty-same-file");
        let _ = cx.update(|cx| open_editor_window(cx, "alpha".to_string(), None));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let dragged = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        dragged.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("shared".to_string(), Some(path.clone()), cx);
            editor.document_dirty = true;
        });

        let _ =
            cx.update(|cx| open_editor_window(cx, "shared target".to_string(), Some(path.clone())));
        cx.run_until_parked();
        let target = active_tabs_handle(cx);

        source
            .update(cx, |tabs, _, cx| tabs.move_tab_to_window(1, target, cx))
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        source
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 2))
            .unwrap();
        target
            .read_with(cx, |tabs, _| assert_eq!(tabs.tab_count(), 1))
            .unwrap();
        cleanup_temp_file(&path);
    }

    #[cfg(all(not(feature = "tui"), not(target_os = "android")))]
    #[rgpui::test]
    async fn merging_window_skips_files_already_open_in_target(cx: &mut TestAppContext) {
        init_tabs_test_app(cx);
        let shared = temp_tab_path("merge-shared");
        let other = temp_tab_path("merge-other");
        let _ = cx.update(|cx| open_editor_window(cx, "shared".to_string(), Some(shared.clone())));
        cx.run_until_parked();
        let source = active_tabs_handle(cx);
        cx.update(|cx| crate::app_menu::dispatch_menu_action(&NewDocument, cx));
        cx.run_until_parked();
        let other_editor = source
            .read_with(cx, |tabs, _| tabs.active_editor_entity())
            .unwrap();
        other_editor.update(cx, |editor, cx| {
            editor.replace_document_from_markdown("other".to_string(), Some(other.clone()), cx);
        });

        let _ = cx
            .update(|cx| open_editor_window(cx, "shared target".to_string(), Some(shared.clone())));
        cx.run_until_parked();
        let target = active_tabs_handle(cx);

        source
            .update(cx, |tabs, _, cx| tabs.merge_into_window(target, cx))
            .unwrap();
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        target
            .read_with(cx, |tabs, _| {
                assert_eq!(tabs.tab_count(), 2);
                assert_eq!(
                    tabs.active_editor_entity().entity_id(),
                    other_editor.entity_id()
                );
                assert!(tabs.all_editor_entities().iter().any(|editor| {
                    editor.read_with(cx, |e, _| e.document_path() == Some(shared.as_path()))
                }));
            })
            .unwrap();
        cleanup_temp_file(&shared);
        cleanup_temp_file(&other);
    }
}
