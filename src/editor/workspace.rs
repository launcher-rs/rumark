//! 轻量工作区面板状态、文件树扫描与大纲解析。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt as _;
use notify::Watcher as _;
use rgpui::input_ui::{Input, InputEvent, InputState};
use rgpui::list::ListItem;
use rgpui::prelude::FluentBuilder as _;
use rgpui::tree::{Tree, TreeEntry, TreeEvent, TreeItem, TreeState};
use rgpui::*;

use super::{BlockKind, Editor};
use crate::i18n::I18nSnapshot;
use crate::theme::{ThemeDimensions, ThemeTypography};

const WORKSPACE_TARGET_RATIO: f32 = 0.15;
const WORKSPACE_MIN_WIDTH: f32 = 240.0;
const WORKSPACE_MAX_WIDTH: f32 = 360.0;
/// 用户拖拽时允许的宽度范围（比自动档更宽，窄屏/宽屏都可用）。
pub(super) const WORKSPACE_PANEL_RESIZE_MIN_WIDTH: f32 = 180.0;
pub(super) const WORKSPACE_PANEL_RESIZE_MAX_WIDTH: f32 = 560.0;
const WORKSPACE_ROW_HEIGHT: f32 = 28.0;
const WORKSPACE_ROW_INDENT: f32 = 18.0;
/// 工作区扫描的最大递归深度：深层目录不再展开，避免卡住 UI。
const WORKSPACE_SCAN_MAX_DEPTH: usize = 12;
/// 单个目录最多读取的条目数，超大目录只取前一批。
const WORKSPACE_SCAN_MAX_ENTRIES: usize = 2000;
/// 版本控制 / 依赖 / 构建产物目录：文件树里没有 Markdown 内容价值，直接跳过。
const WORKSPACE_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".idea",
    ".vscode",
    ".next",
    ".cache",
];

#[derive(Clone)]
struct WorkspaceSearchHit {
    path: PathBuf,
    line: usize,
    preview: String,
}

enum WorkspaceSearchMessage {
    Batch(Vec<WorkspaceSearchHit>),
    Finished(std::result::Result<(), String>),
}

struct WorkspaceSearchWindow {
    root: PathBuf,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    hits: Vec<WorkspaceSearchHit>,
    status: String,
    search_task: Option<Task<()>>,
    search_generation: u64,
    searching: bool,
    watcher: Option<notify::RecommendedWatcher>,
    watcher_task: Option<Task<()>>,
}

impl WorkspaceSearchWindow {
    fn open(root: PathBuf, cx: &mut App) {
        let bounds = Bounds::centered(None, size(px(860.0), px(640.0)), cx);
        let handle = cx
            .open_window(
                crate::app_menu::rumark_window_options(bounds),
                move |window, cx| {
                    cx.new(|cx| {
                        let query = cx.new(|cx| InputState::new(window, cx).submit_on_enter(true));
                        let replacement =
                            cx.new(|cx| InputState::new(window, cx).submit_on_enter(true));
                        cx.subscribe(&query, Self::on_query_event).detach();
                        let (watch_sender, mut watch_events) = futures::channel::mpsc::unbounded();
                        let watch_root = root.clone();
                        let watcher = match notify::recommended_watcher(
                            move |event: notify::Result<notify::Event>| {
                                if event.is_ok_and(|event| {
                                    event.paths.iter().any(|path| is_markdown_file(path))
                                }) {
                                    let _ = watch_sender.unbounded_send(());
                                }
                            },
                        ) {
                            Ok(mut watcher) => {
                                match watcher.watch(&watch_root, notify::RecursiveMode::Recursive) {
                                    Ok(()) => Some(watcher),
                                    Err(error) => {
                                        crate::notifications::record(
                                            crate::notifications::Level::Warn,
                                            format!(
                                                "无法监听工作区变化 '{}': {error}",
                                                watch_root.display()
                                            ),
                                        );
                                        None
                                    }
                                }
                            }
                            Err(error) => {
                                crate::notifications::record(
                                    crate::notifications::Level::Warn,
                                    format!("无法启动工作区文件监听：{error}"),
                                );
                                None
                            }
                        };
                        let mut view = Self {
                            root,
                            query,
                            replacement,
                            hits: Vec::new(),
                            status: String::new(),
                            search_task: None,
                            search_generation: 0,
                            searching: false,
                            watcher,
                            watcher_task: None,
                        };
                        if view.watcher.is_some() {
                            let weak = cx.entity().downgrade();
                            view.watcher_task = Some(cx.spawn(async move |_this, cx| {
                                while watch_events.next().await.is_some() {
                                    cx.background_executor()
                                        .timer(Duration::from_millis(180))
                                        .await;
                                    while watch_events.try_recv().is_ok() {}
                                    let _ = weak.update(cx, |this, cx| this.search(cx));
                                }
                            }));
                        }
                        view
                    })
                },
            )
            .expect("workspace search window should open");
        handle
            .update(cx, |_, window, _| window.activate_window())
            .expect("newly opened search window should be updateable");
    }

    fn on_query_event(
        &mut self,
        _input: Entity<InputState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.search(cx);
        }
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().trim().to_string();
        self.search_generation = self.search_generation.wrapping_add(1);
        self.search_task = None;
        self.searching = false;
        if query.is_empty() {
            self.hits.clear();
            self.status.clear();
            cx.notify();
            return;
        }
        let generation = self.search_generation;
        let root = self.root.clone();
        let weak = cx.entity().downgrade();
        self.hits.clear();
        self.status = cx
            .global::<crate::i18n::I18nManager>()
            .snapshot()
            .t("workspace_searching", &[]);
        self.searching = true;
        let (batch_sender, mut batch_receiver) = futures::channel::mpsc::unbounded();
        let scan_task = cx.background_executor().spawn(async move {
            let mut batch = Vec::new();
            let mut last_batch = Instant::now();
            let result = search_workspace(&root, &query, |hit| {
                batch.push(hit);
                if batch.len() >= 50 || last_batch.elapsed() >= Duration::from_millis(50) {
                    let _ = batch_sender
                        .unbounded_send(WorkspaceSearchMessage::Batch(std::mem::take(&mut batch)));
                    last_batch = Instant::now();
                }
            })
            .map_err(|error| error.to_string());
            if !batch.is_empty() {
                let _ = batch_sender.unbounded_send(WorkspaceSearchMessage::Batch(batch));
            }
            let _ = batch_sender.unbounded_send(WorkspaceSearchMessage::Finished(result));
        });
        self.search_task = Some(cx.spawn(async move |_this, cx| {
            while let Some(message) = batch_receiver.next().await {
                let is_finished = matches!(&message, WorkspaceSearchMessage::Finished(_));
                let _ = weak.update(cx, |this, cx| {
                    if this.search_generation != generation {
                        return;
                    }
                    let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
                    match message {
                        WorkspaceSearchMessage::Batch(batch) => this.hits.extend(batch),
                        WorkspaceSearchMessage::Finished(Ok(())) => {
                            this.searching = false;
                            let count = this.hits.len().to_string();
                            this.status =
                                i18n.t("workspace_search_matches", &[("count", count.as_str())]);
                        }
                        WorkspaceSearchMessage::Finished(Err(error)) => {
                            this.searching = false;
                            let path = this.root.display().to_string();
                            this.status = i18n.t(
                                "workspace_search_failed",
                                &[("path", path.as_str()), ("error", error.as_str())],
                            );
                        }
                    }
                    cx.notify();
                });
                if is_finished {
                    break;
                }
            }
            scan_task.await;
        }));
        cx.notify();
    }

    fn replace_all(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.searching {
            return;
        }
        let query = self.query.read(cx).value().to_string();
        if query.is_empty() {
            return;
        }
        let replacement = self.replacement.read(cx).value().to_string();
        let paths = self
            .hits
            .iter()
            .map(|hit| hit.path.clone())
            .collect::<HashSet<_>>();
        let mut changed = 0usize;
        for path in paths {
            let Ok(mut text) = crate::editor::read_markdown_file(&path) else {
                continue;
            };
            if text.contains(&query) {
                text = text.replace(&query, &replacement);
                if crate::atomic_file::write_text(&path, &text).is_ok() {
                    changed += 1;
                }
            }
        }
        crate::notifications::record(
            crate::notifications::Level::Info,
            format!("工作区搜索替换完成：已写入 {changed} 个文件"),
        );
        self.search(cx);
    }

    fn open_hit(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match crate::editor::read_markdown_file(&path) {
            Ok(markdown) => {
                crate::app_menu::open_editor_window(cx, markdown, Some(path));
            }
            Err(error) => crate::notifications::record(
                crate::notifications::Level::Error,
                format!("打开搜索结果失败：{}：{error}", path.display()),
            ),
        }
    }
}

impl Render for WorkspaceSearchWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _watcher_lifetime = (&self.watcher, &self.watcher_task);
        let theme = Theme::global(cx).clone();
        let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
        let title = i18n.t("workspace_search_title", &[]);
        window.set_window_title(format!("Rumark - {title}").as_str());
        let query = self.query.clone();
        let replacement = self.replacement.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .text_size(px(17.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(self.root.display().to_string()),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("workspace_search_query", &[])),
            )
            .child(
                h_flex()
                    .gap(px(8.0))
                    .child(div().flex_1().child(Input::new(&query)))
                    .child(
                        Button::new("workspace-search-run")
                            .label(i18n.t("workspace_search_run", &[]))
                            .on_click(cx.listener(|this, _, _, cx| this.search(cx))),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("workspace_search_replacement", &[])),
            )
            .child(
                h_flex()
                    .gap(px(8.0))
                    .child(div().flex_1().child(Input::new(&replacement)))
                    .child(
                        Button::new("workspace-search-replace-all")
                            .label(i18n.t("workspace_search_replace_all", &[]))
                            .on_click(cx.listener(Self::replace_all)),
                    ),
            )
            .child(
                div()
                    .h(px(24.0))
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(self.status.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .children(self.hits.iter().map(|hit| {
                        let label = format!(
                            "{}:{}  {}",
                            hit.path
                                .strip_prefix(&self.root)
                                .unwrap_or(&hit.path)
                                .display(),
                            hit.line,
                            hit.preview.trim()
                        );
                        let path = hit.path.clone();
                        div()
                            .id(SharedString::from(format!(
                                "workspace-search-hit-{}-{}",
                                path.display(),
                                hit.line
                            )))
                            .w_full()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .hover(|this| this.bg(theme.border))
                            .child(label)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open_hit(path.clone(), cx)),
                            )
                    })),
            )
    }
}

fn search_workspace(
    root: &Path,
    query: &str,
    mut on_hit: impl FnMut(WorkspaceSearchHit),
) -> anyhow::Result<()> {
    if !fs::metadata(root)?.is_dir() {
        anyhow::bail!("workspace root is not a directory");
    }
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|entry| {
            !entry.file_type().is_some_and(|kind| kind.is_dir())
                || !is_ignored_workspace_dir(entry.path())
        })
        .build();
    let mut count = 0usize;
    for entry in walker {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !entry.file_type().is_some_and(|kind| kind.is_file()) || !is_markdown_file(path) {
            continue;
        }
        let Ok(text) = crate::editor::read_markdown_file(path) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            if line.contains(query) {
                on_hit(WorkspaceSearchHit {
                    path: path.to_path_buf(),
                    line: index + 1,
                    preview: line.chars().take(240).collect(),
                });
                count += 1;
                if count >= 500 {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceTreeKind {
    Directory(PathBuf),
    MarkdownFile(PathBuf),
    Heading { line: usize, level: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkspaceTreeNode {
    id: String,
    label: String,
    kind: WorkspaceTreeKind,
    children: Vec<WorkspaceTreeNode>,
    loaded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorkspaceSelection {
    File(PathBuf),
    Outline(String),
}

#[derive(Default)]
pub(super) struct WorkspaceState {
    pub(super) is_open: bool,
    pub(super) outline_panel_open: bool,
    root: Option<PathBuf>,
    file_tree: Option<WorkspaceTreeNode>,
    file_error: Option<String>,
    /// 文件树是否因条目过多被截断（仅显示前 `WORKSPACE_SCAN_MAX_ENTRIES` 项）。
    file_tree_truncated: bool,
    /// 文件节点标识到种类的映射（框架树行渲染时查图标与点击行为）。
    file_kind_map: Rc<BTreeMap<String, WorkspaceTreeKind>>,
    outline_tree: Vec<WorkspaceTreeNode>,
    /// 大纲对应的（内容指纹, 是否源码模式），未变时跳过重建。
    outline_key: Option<(u64, bool)>,
    /// 大纲首次打开时是否已展开所有有子项的标题。
    outline_initialized: bool,
    expanded: HashSet<String>,
    selected: Option<WorkspaceSelection>,
    /// 用户拖拽后的侧边栏宽度（`None` 表示跟随视口自动计算）。
    pub(super) panel_width: Option<f32>,
    /// 侧边栏拖拽会话（按下时的指针横坐标与起始宽度）。
    pub(super) resize_drag: Option<WorkspacePanelResizeDrag>,
}

/// 侧边栏宽度拖拽会话。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WorkspacePanelResizeDrag {
    start_x: f32,
    start_width: f32,
}

impl Editor {
    fn open_workspace_search(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(root) = self.workspace.root.clone() {
            WorkspaceSearchWindow::open(root, cx);
        }
    }

    /// 开关固定在窗口右侧的大纲面板。
    pub(crate) fn toggle_outline_panel(&mut self, cx: &mut Context<Self>) {
        self.workspace.outline_panel_open = !self.workspace.outline_panel_open;
        self.workspace.is_open = false;
        self.pending_workspace_open = None;
        if self.workspace.outline_panel_open {
            self.sync_workspace_outline(cx);
            if !self.workspace.outline_initialized && !self.workspace.outline_tree.is_empty() {
                expand_outline_nodes(&self.workspace.outline_tree, &mut self.workspace.expanded);
                self.workspace.outline_initialized = true;
                self.sync_outline_tree_state(cx);
            }
        }
        cx.notify();
    }

    /// 开关工作区抽屉（打开时同步文件树与大纲）。
    pub(crate) fn toggle_workspace_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.is_open {
            self.workspace.is_open = false;
            self.pending_workspace_open = None;
        } else {
            self.dismiss_contextual_overlays(cx);
            self.workspace.outline_panel_open = false;
            self.workspace.is_open = true;
            self.sync_workspace_models(cx);
            window.activate_window();
        }
        cx.notify();
    }

    /// 响应开关工作区动作。
    pub(crate) fn on_toggle_workspace_action(
        &mut self,
        _: &crate::components::ToggleWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_workspace_drawer(window, cx);
    }

    /// 文档路径变化后同步工作区模型（打开时即时同步）。
    ///
    /// 文件树不在这里清空：交由 `sync_workspace_file_tree` 按根目录是否变化决定，
    /// 同一目录内切换文档时走“仅更新选中项”的快速路径，避免同步全量重扫目录卡 UI。
    pub(super) fn sync_workspace_after_document_path_change(&mut self, cx: &mut Context<Self>) {
        self.workspace.outline_key = None;
        if self.workspace.is_open {
            self.sync_workspace_models(cx);
        }
    }

    /// 同步工作区文件树与大纲模型。
    fn sync_workspace_models(&mut self, cx: &mut Context<Self>) {
        self.sync_workspace_file_tree(cx);
        self.sync_workspace_outline(cx);
    }

    /// 获取当前文件所在目录作为工作区根目录。
    fn workspace_root_for_current_file(&self) -> Option<PathBuf> {
        let file_path = self.file_path.as_ref()?;
        if self.workspace.is_open
            && let Some(root) = self.workspace.root.as_ref()
            && file_path.starts_with(root)
        {
            return Some(root.clone());
        }
        file_path.parent().map(Path::to_path_buf)
    }

    /// 同步工作区文件树（根目录不变时仅更新选中项）。
    fn sync_workspace_file_tree(&mut self, cx: &mut Context<Self>) {
        let next_root = self.workspace_root_for_current_file();
        if self.workspace.root == next_root && self.workspace.file_tree.is_some() {
            self.workspace.selected = self
                .file_path
                .as_ref()
                .map(|path| WorkspaceSelection::File(path.clone()));
            self.sync_file_tree_selection(cx);
            return;
        }

        self.workspace.root = next_root.clone();
        self.workspace.file_tree = None;
        self.workspace.file_error = None;
        self.workspace.file_tree_truncated = false;

        let Some(root) = next_root else {
            self.workspace.selected = None;
            self.sync_file_tree_state(cx);
            return;
        };

        // 校验根路径是否有效。
        if root.as_os_str().is_empty() {
            self.workspace.file_error = Some("Invalid workspace path: empty path".to_string());
            self.workspace.selected = None;
            self.sync_file_tree_state(cx);
            return;
        }

        match scan_workspace_dir(&root) {
            Ok((tree, truncated)) => {
                self.workspace.expanded.insert(tree.id.clone());
                self.workspace.file_tree = Some(tree);
                self.workspace.file_tree_truncated = truncated;
                self.workspace.selected = self
                    .file_path
                    .as_ref()
                    .map(|path| WorkspaceSelection::File(path.clone()));
            }
            Err(err) => {
                self.workspace.file_tree_truncated = false;
                self.workspace.file_error = Some(err.to_string());
            }
        }
        self.sync_file_tree_state(cx);
    }

    /// 由文件树模型重建框架树（含种类映射；恢复展开与选中）。
    fn sync_file_tree_state(&mut self, cx: &mut Context<Self>) {
        let items = self
            .workspace
            .file_tree
            .as_ref()
            .map(|root| vec![file_tree_item(root, &self.workspace.expanded)])
            .unwrap_or_default();
        let mut kinds = BTreeMap::new();
        if let Some(root) = self.workspace.file_tree.as_ref() {
            collect_file_kinds(root, &mut kinds);
        }
        self.workspace.file_kind_map = Rc::new(kinds);
        let selected_id = match &self.workspace.selected {
            Some(WorkspaceSelection::File(path)) => Some(file_node_id(path)),
            _ => None,
        };
        self.file_tree_state.update(cx, |state, cx| {
            state.set_items(items, cx);
            if let Some(id) = selected_id {
                state.set_selected_item(Some(&TreeItem::new(id, "")), cx);
            }
        });
    }

    /// 文件未变时同步框架树选中（跨文件导航跟随高亮；大纲选中时清空）。
    fn sync_file_tree_selection(&mut self, cx: &mut Context<Self>) {
        let expected = match &self.workspace.selected {
            Some(WorkspaceSelection::File(path)) => Some(file_node_id(path)),
            _ => None,
        };
        let current = self
            .file_tree_state
            .read(cx)
            .selected_item()
            .map(|item| item.id.to_string());
        if current == expected {
            return;
        }
        if let Some(id) = expected {
            self.file_tree_state.update(cx, |state, cx| {
                state.set_selected_item(Some(&TreeItem::new(id, "")), cx);
            });
        } else {
            self.file_tree_state.update(cx, |state, cx| {
                state.set_selected_index(None, cx);
            });
        }
    }

    /// 框架文件树事件：展开/折叠回写 `expanded`，点击/回车确认文件延迟打开（目录仅切换展开）。
    pub(super) fn on_workspace_tree_event(
        &mut self,
        _state: Entity<TreeState>,
        event: &TreeEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TreeEvent::Expanded(id) => {
                self.workspace.expanded.insert(id.to_string());
                let directory = self.workspace.file_kind_map.get(id.as_str()).cloned();
                if let Some(WorkspaceTreeKind::Directory(path)) = directory
                    && let Some(root) = self.workspace.root.as_deref()
                {
                    let depth = path
                        .strip_prefix(root)
                        .map(|relative| relative.components().count())
                        .unwrap_or(WORKSPACE_SCAN_MAX_DEPTH);
                    if let Some(tree) = self.workspace.file_tree.as_mut()
                        && let Some(truncated) =
                            load_workspace_directory(tree, id.as_str(), &path, depth)
                    {
                        self.workspace.file_tree_truncated |= truncated;
                        self.sync_file_tree_state(cx);
                    }
                }
            }
            TreeEvent::Collapsed(id) => {
                self.workspace.expanded.remove(id.as_str());
            }
            TreeEvent::Selected(id) | TreeEvent::Confirmed(id) => {
                let kind = self.workspace.file_kind_map.get(id.as_str()).cloned();
                // 事件无 `Window`，文件打开延迟到渲染侧消费。
                if let Some(WorkspaceTreeKind::MarkdownFile(path)) = kind {
                    self.workspace.selected = Some(WorkspaceSelection::File(path.clone()));
                    self.pending_workspace_open = Some(path);
                    // 文件选中即清掉大纲高亮（旧自研大纲按 `selected` 派生高亮，框架树需显式同步）。
                    self.sync_outline_tree_selection(cx);
                    cx.notify();
                }
            }
        }
    }

    /// 按当前文档源码同步大纲树（内容指纹与视图模式未变时跳过）。
    fn sync_workspace_outline(&mut self, cx: &mut Context<Self>) {
        let derived = self.derived_document(cx);
        let is_source = self.view_mode == super::ViewMode::Source;
        let key = (derived.fingerprint(), is_source);
        if self.workspace.outline_key == Some(key) {
            return;
        }

        let source = if is_source {
            &derived.raw_source
        } else {
            &derived.markdown
        };
        let outline = build_outline_tree(source);
        prune_outline_state(&mut self.workspace, &outline);
        self.workspace.outline_tree = outline;
        self.workspace.outline_key = Some(key);
        self.sync_outline_tree_state(cx);
    }

    /// 由大纲模型重建框架树（含恢复展开与选中）。
    fn sync_outline_tree_state(&mut self, cx: &mut Context<Self>) {
        let items = self
            .workspace
            .outline_tree
            .iter()
            .map(|node| outline_tree_item(node, &self.workspace.expanded))
            .collect::<Vec<_>>();
        let selected_id = match &self.workspace.selected {
            Some(WorkspaceSelection::Outline(id)) => Some(id.clone()),
            _ => None,
        };
        self.outline_tree_state.update(cx, |state, cx| {
            state.set_items(items, cx);
            match selected_id {
                Some(id) => state.set_selected_item(Some(&TreeItem::new(id, "")), cx),
                None => state.set_selected_index(None, cx),
            }
        });
    }

    /// 同步框架大纲树选中（与 `workspace.selected` 对齐，不一致时才写）。
    fn sync_outline_tree_selection(&mut self, cx: &mut Context<Self>) {
        let expected = match &self.workspace.selected {
            Some(WorkspaceSelection::Outline(id)) => Some(id.clone()),
            _ => None,
        };
        let current = self
            .outline_tree_state
            .read(cx)
            .selected_item()
            .map(|item| item.id.to_string());
        if current == expected {
            return;
        }
        match expected {
            Some(id) => self.outline_tree_state.update(cx, |state, cx| {
                state.set_selected_item(Some(&TreeItem::new(id, "")), cx);
            }),
            None => self.outline_tree_state.update(cx, |state, cx| {
                state.set_selected_index(None, cx);
            }),
        }
    }

    /// 框架大纲树事件：展开/折叠回写 `expanded`，点击/回车确认标题选中并跳转到正文。
    pub(super) fn on_outline_tree_event(
        &mut self,
        _state: Entity<TreeState>,
        event: &TreeEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            TreeEvent::Expanded(id) => {
                self.workspace.expanded.insert(id.to_string());
                self.workspace.outline_panel_open = true;
                self.workspace.is_open = false;
            }
            TreeEvent::Collapsed(id) => {
                self.workspace.expanded.remove(id.as_str());
                self.workspace.outline_panel_open = true;
                self.workspace.is_open = false;
            }
            TreeEvent::Selected(id) | TreeEvent::Confirmed(id) => {
                self.select_outline_node(id.to_string(), cx);
            }
        }
        cx.notify();
    }

    /// 选中大纲节点（同时清空两棵框架树的对方选中，保持旧“单选”语义），并跳转到对应标题。
    fn select_outline_node(&mut self, id: String, cx: &mut Context<Self>) {
        let line = find_outline_line(&self.workspace.outline_tree, &id);
        self.workspace.selected = Some(WorkspaceSelection::Outline(id));
        self.file_tree_state.update(cx, |state, cx| {
            state.set_selected_index(None, cx);
        });
        self.sync_outline_tree_selection(cx);
        // 点击即跳转：把源码行换算为偏移，经当前视图快照定位并滚动到视口。
        if let Some(line) = line {
            let source = self.serialized_document_text(cx);
            let mut offset = 0usize;
            for (index, text) in source.split_inclusive('\n').enumerate() {
                if index == line {
                    break;
                }
                offset += text.len();
            }
            offset = offset.min(source.len());
            self.apply_selection_snapshot_in_current_mode(
                &super::SelectionUndoSnapshot {
                    range: offset..offset,
                    reversed: false,
                },
                true,
                cx,
            );
            self.request_active_block_scroll_into_view(cx);
        }
        cx.notify();
    }

    /// 打开工作区中的文件（脏文档先弹窗确认）。
    fn open_workspace_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.selected = Some(WorkspaceSelection::File(path.clone()));
        self.request_dropped_markdown_replace(path, window, cx);
    }

    /// 获取侧边栏当前生效宽度（用户拖过用拖拽值，否则跟随视口自动计算）。
    pub(super) fn workspace_effective_panel_width(&self, viewport_width: f32) -> f32 {
        match self.workspace.panel_width {
            Some(width) => clamp_workspace_panel_resize_width(width),
            None => workspace_panel_width_for_viewport(viewport_width),
        }
    }

    /// 开始侧边栏拖拽（记录按下时的指针横坐标与起始宽度）。
    pub(super) fn start_workspace_panel_resize(
        &mut self,
        start_x: f32,
        start_width: f32,
        cx: &mut Context<Self>,
    ) {
        self.workspace.resize_drag = Some(WorkspacePanelResizeDrag {
            start_x,
            start_width,
        });
        cx.notify();
    }

    /// 更新侧边栏拖拽宽度（超出范围时夹取）。
    pub(super) fn update_workspace_panel_resize(&mut self, current_x: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.workspace.resize_drag else {
            return;
        };
        self.workspace.panel_width = Some(clamp_workspace_panel_resize_width(
            drag.start_width + (current_x - drag.start_x),
        ));
        cx.notify();
    }

    /// 结束侧边栏拖拽会话。
    pub(super) fn end_workspace_panel_resize(&mut self, cx: &mut Context<Self>) {
        if self.workspace.resize_drag.take().is_some() {
            cx.notify();
        }
    }

    /// 重置侧边栏宽度为跟随视口自动计算（双击分隔条时调用）。
    pub(super) fn reset_workspace_panel_width(&mut self, cx: &mut Context<Self>) {
        self.workspace.panel_width = None;
        self.workspace.resize_drag = None;
        cx.notify();
    }

    /// 按下分隔条开始拖拽（记录指针横坐标与当前生效宽度）。
    pub(super) fn on_workspace_panel_resize_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewport_width = f32::from(window.viewport_size().width);
        let start_width = self.workspace_effective_panel_width(viewport_width);
        self.start_workspace_panel_resize(f32::from(event.position.x), start_width, cx);
        cx.stop_propagation();
    }

    /// 拖拽中更新侧边栏宽度（非拖拽移动直接忽略）。
    pub(super) fn on_workspace_panel_resize_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.resize_drag.is_none() || !event.dragging() {
            return;
        }
        self.update_workspace_panel_resize(f32::from(event.position.x), cx);
    }

    /// 松开鼠标结束侧边栏拖拽。
    pub(super) fn on_workspace_panel_resize_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_workspace_panel_resize(cx);
    }

    /// 双击分隔条恢复自动宽度。
    pub(super) fn on_workspace_panel_resize_reset(
        &mut self,
        _event: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_workspace_panel_width(cx);
    }

    /// 渲染工作区文件面板。
    pub(super) fn render_workspace_panel(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.workspace.is_open {
            return None;
        }

        self.sync_workspace_models(cx);
        // 框架树点击文件的延迟打开（树事件无 `Window`，在此消费）。
        if let Some(path) = self.pending_workspace_open.take() {
            self.open_workspace_file(path, window, cx);
        }
        let d = &ThemeDimensions::DEFAULT;
        let title = i18n.t("workspace_tab_files", &[]);
        let body = self.render_workspace_files_tree(theme, i18n);

        Some(
            div()
                .id("workspace-panel")
                .debug_selector(|| "workspace-panel".to_string())
                .h_full()
                .w(px(panel_width))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .bg(theme.popover)
                // 右侧分隔线由拖拽手柄的 1px 线承担，此处不再画边框，避免出现双竖线。
                .child(
                    div()
                        .px(px(12.0))
                        .pt(px(12.0))
                        .pb(px(8.0))
                        .flex()
                        .border_b(px(d.dialog_border_width))
                        .border_color(theme.border)
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(div().text_color(theme.foreground).child(title))
                                .child(
                                    Button::new("workspace-search-open")
                                        .label(i18n.t("workspace_search_open", &[]))
                                        .on_click(cx.listener(Self::open_workspace_search)),
                                ),
                        ),
                )
                .child(body)
                .into_any_element(),
        )
    }

    /// 渲染独立的右侧大纲面板。
    pub(super) fn render_outline_sidebar(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        panel_width: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.workspace.outline_panel_open {
            return None;
        }

        self.sync_workspace_outline(cx);
        let d = &ThemeDimensions::DEFAULT;
        let header = div()
            .px(px(12.0))
            .pt(px(12.0))
            .pb(px(8.0))
            .flex()
            .border_b(px(d.dialog_border_width))
            .border_color(theme.border)
            .child(
                div()
                    .text_color(theme.foreground)
                    .child(i18n.t("workspace_tab_outline", &[])),
            );

        Some(
            div()
                .id("outline-sidebar")
                .debug_selector(|| "outline-sidebar".to_string())
                .h_full()
                .w(px(panel_width))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .bg(theme.popover)
                .border_l(px(d.dialog_border_width))
                .border_color(theme.border)
                .child(header)
                .child(self.render_workspace_outline_tree(theme, i18n))
                .into_any_element(),
        )
    }

    /// 渲染工作区文件树（含空状态与报错状态；列表由框架树承载）。
    fn render_workspace_files_tree(&self, theme: &Theme, i18n: &I18nSnapshot) -> AnyElement {
        if self.workspace.root.is_none() {
            let title = i18n.t("workspace_no_file_title", &[]);
            let message = i18n.t("workspace_no_file_message", &[]);
            return self.render_workspace_empty_state(title.as_str(), message.as_str(), theme);
        }

        if let Some(error) = self.workspace.file_error.as_ref() {
            let title = i18n.t("workspace_scan_failed", &[]);
            return self.render_workspace_empty_state(title.as_str(), error, theme);
        }

        if self.workspace.file_tree.is_none() {
            let message = i18n.t("workspace_empty_files", &[]);
            return self.render_workspace_empty_state("", message.as_str(), theme);
        }

        let kinds = self.workspace.file_kind_map.clone();
        let tree = Tree::new(&self.file_tree_state, move |ix, entry, selected, _, cx| {
            render_file_tree_row(ix, entry, selected, &kinds, cx)
        });

        let panel = div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .px(px(8.0))
            .py(px(10.0))
            .child(tree);

        if self.workspace.file_tree_truncated {
            // 数字走参数，避免常量调整后文案与实际截断值脱节。
            let limit = WORKSPACE_SCAN_MAX_ENTRIES.to_string();
            let hint = i18n.t("workspace_files_truncated", &[("limit", limit.as_str())]);
            panel.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .pt(px(6.0))
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(hint)),
            )
        } else {
            panel
        }
        .into_any_element()
    }

    /// 渲染工作区大纲树（为空时显示空状态；列表由框架树承载）。
    fn render_workspace_outline_tree(&self, theme: &Theme, i18n: &I18nSnapshot) -> AnyElement {
        if self.workspace.outline_tree.is_empty() {
            let message = i18n.t("workspace_empty_outline", &[]);
            return self.render_workspace_empty_state("", message.as_str(), theme);
        }

        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .px(px(8.0))
            .py(px(10.0))
            .child(Tree::new(
                &self.outline_tree_state,
                move |ix, entry, selected, _, cx| render_outline_tree_row(ix, entry, selected, cx),
            ))
            .into_any_element()
    }

    /// 渲染工作区空状态（窄栏内居中换行，不再用框架 `EmptyState` 以免定宽内边距撑出横向溢出）。
    fn render_workspace_empty_state(
        &self,
        title: &str,
        message: &str,
        theme: &Theme,
    ) -> AnyElement {
        // 无标题的调用点把说明文字提升为标题。
        let (title, description) = if title.is_empty() {
            (message.to_string(), None)
        } else {
            (title.to_string(), Some(message.to_string()))
        };
        let t = &ThemeTypography::DEFAULT;
        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .px(px(16.0))
            .py(px(24.0))
            .child(
                div()
                    .w_full()
                    .max_w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .max_w_full()
                            .text_align(TextAlign::Center)
                            .text_size(px(14.0))
                            .line_height(px(t.text_size * t.text_line_height))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .when_some(description, |this, description| {
                        this.child(
                            div()
                                .w_full()
                                .max_w_full()
                                .text_align(TextAlign::Center)
                                .text_size(px(12.0))
                                .line_height(px(12.0 * 1.6))
                                .text_color(theme.muted_foreground)
                                .child(description),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// 由大纲模型构造框架树节点（展开态取自工作区 `expanded` 集合）。
fn outline_tree_item(node: &WorkspaceTreeNode, expanded: &HashSet<String>) -> TreeItem {
    let has_children = !node.children.is_empty();
    TreeItem::new(node.id.clone(), node.label.clone())
        .expanded(has_children && expanded.contains(&node.id))
        .children(
            node.children
                .iter()
                .map(|child| outline_tree_item(child, expanded)),
        )
}

/// 渲染框架大纲树的一行（箭头 + 标签；标题节点无图标，选中走框架 `list` 样式）。
fn render_outline_tree_row(ix: usize, entry: &TreeEntry, selected: bool, cx: &mut App) -> ListItem {
    let theme = Theme::global(cx).clone();
    let t = &ThemeTypography::DEFAULT;
    let arrow = if entry.is_folder() {
        if entry.is_expanded() { "v" } else { ">" }
    } else {
        ""
    };
    ListItem::new(ix)
        .debug_selector(move || format!("ws-tree-row-{ix}"))
        .h(px(WORKSPACE_ROW_HEIGHT))
        .pl(px(8.0 + entry.depth() as f32 * WORKSPACE_ROW_INDENT))
        .rounded(px(6.0))
        .cursor_pointer()
        .selected(selected)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(theme.muted_foreground)
                        .child(arrow),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .truncate()
                        .text_size(px(t.text_size * 0.9))
                        .line_height(px(t.text_size * t.text_line_height))
                        .text_color(if selected {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(entry.item().label.clone()),
                ),
        )
}
/// 空目录按叶子处理（无箭头），与旧自研渲染的 `has_children` 语义一致。
fn file_tree_item(node: &WorkspaceTreeNode, expanded: &HashSet<String>) -> TreeItem {
    let mut children = node
        .children
        .iter()
        .map(|child| file_tree_item(child, expanded))
        .collect::<Vec<_>>();
    if matches!(node.kind, WorkspaceTreeKind::Directory(_)) && !node.loaded {
        children.push(TreeItem::new(format!("{}:loading", node.id), "").disabled(true));
    }
    let has_children = !children.is_empty();
    TreeItem::new(node.id.clone(), node.label.clone())
        .expanded(has_children && expanded.contains(&node.id))
        .children(children)
}

/// 收集文件节点标识到种类的映射（框架树行渲染时查图标；空目录靠此正确显示文件夹图标）。
fn collect_file_kinds(node: &WorkspaceTreeNode, kinds: &mut BTreeMap<String, WorkspaceTreeKind>) {
    kinds.insert(node.id.clone(), node.kind.clone());
    for child in &node.children {
        collect_file_kinds(child, kinds);
    }
}

/// 渲染框架文件树的一行（箭头 + 图标 + 标签；复刻旧自研行的视觉）。
fn render_file_tree_row(
    ix: usize,
    entry: &TreeEntry,
    selected: bool,
    kinds: &BTreeMap<String, WorkspaceTreeKind>,
    cx: &mut App,
) -> ListItem {
    let theme = Theme::global(cx).clone();
    let t = &ThemeTypography::DEFAULT;
    let arrow = if entry.is_folder() {
        if entry.is_expanded() { "v" } else { ">" }
    } else {
        ""
    };
    let folder_color = Hsla::from(rgba(0xf59e0bff));
    let (icon_path, icon_data, icon_color) = match kinds.get(entry.item().id.as_str()) {
        Some(WorkspaceTreeKind::Directory(_)) | None if entry.is_folder() => (
            IconName::Folder.path(),
            Some(IconName::Folder.bytes()),
            folder_color,
        ),
        Some(WorkspaceTreeKind::MarkdownFile(_)) | None => (
            IconName::File.path(),
            Some(IconName::File.bytes()),
            Hsla::from(rgba(0x2563ebff)),
        ),
        _ => (
            IconName::Folder.path(),
            Some(IconName::Folder.bytes()),
            folder_color,
        ),
    };
    ListItem::new(ix)
        .debug_selector(move || format!("ws-tree-row-{ix}"))
        .h(px(WORKSPACE_ROW_HEIGHT))
        .pl(px(8.0 + entry.depth() as f32 * WORKSPACE_ROW_INDENT))
        .rounded(px(6.0))
        .cursor_pointer()
        .selected(selected)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(theme.muted_foreground)
                        .child(arrow),
                )
                .child(
                    svg()
                        .path(icon_path)
                        .when_some(icon_data, |svg, data| svg.data(data))
                        .size(px(16.0))
                        .flex_shrink_0()
                        .text_color(icon_color)
                        .into_any_element(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .truncate()
                        .text_size(px(t.text_size * 0.9))
                        .line_height(px(t.text_size * t.text_line_height))
                        .text_color(if selected {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(entry.item().label.clone()),
                ),
        )
}

/// 判断路径是否为 Markdown 文件（`md` 后缀）。
fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("md"))
}

/// 判断目录是否属于跳过名单（大小写不敏感，兼容 Windows）。
fn is_ignored_workspace_dir(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    WORKSPACE_IGNORED_DIRS
        .iter()
        .any(|ignored| name.eq_ignore_ascii_case(ignored))
}

/// 扫描目录生成工作区文件树（仅目录与 Markdown 文件）。
fn scan_workspace_dir(path: &Path) -> Result<(WorkspaceTreeNode, bool)> {
    scan_workspace_dir_at(path, 0, true, WORKSPACE_SCAN_MAX_ENTRIES)
}

/// 只读取当前目录的直接子项，子目录内容等展开时再扫描。
///
/// 根目录不可读仍是错误（交给 UI 提示）；子目录不可读或单条 entry 失败只
/// 降级成空节点 / 跳过，不让整棵树消失。深度与条目上限防止大目录卡 UI。
///
/// 返回 `(节点, 是否截断)`：当前目录的条目超过 `max_entries` 时为 true，调用方据此向用户提示文件树不完整。`max_entries` 仅供
/// 测试传入较小上限，生产路径固定用 `WORKSPACE_SCAN_MAX_ENTRIES`。
fn scan_workspace_dir_at(
    path: &Path,
    depth: usize,
    is_root: bool,
    max_entries: usize,
) -> Result<(WorkspaceTreeNode, bool)> {
    let empty_node = || WorkspaceTreeNode {
        id: file_node_id(path),
        label: file_label(path),
        kind: WorkspaceTreeKind::Directory(path.to_path_buf()),
        children: Vec::new(),
        loaded: true,
    };

    if depth >= WORKSPACE_SCAN_MAX_DEPTH {
        return Ok((empty_node(), false));
    }

    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(err) if is_root => {
            return Err(
                anyhow::Error::new(err).context(format!("failed to read '{}'", path.display()))
            );
        }
        Err(_) => return Ok((empty_node(), false)),
    };

    // 收到上限即停，只多看一条用于判断是否还有更多：避免大目录全量入内存。
    let mut all_children = Vec::new();
    let mut truncated = false;
    for entry in entries {
        let Ok(entry) = entry else { continue };
        if all_children.len() >= max_entries {
            truncated = true;
            break;
        }
        all_children.push(entry);
    }

    let mut children = Vec::new();
    for entry in all_children {
        let entry_path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if is_ignored_workspace_dir(&entry_path) {
                continue;
            }
            children.push(WorkspaceTreeNode {
                id: file_node_id(&entry_path),
                label: file_label(&entry_path),
                kind: WorkspaceTreeKind::Directory(entry_path),
                children: Vec::new(),
                loaded: depth + 1 >= WORKSPACE_SCAN_MAX_DEPTH,
            });
        } else if file_type.is_file() && is_markdown_file(&entry_path) {
            children.push(WorkspaceTreeNode {
                id: file_node_id(&entry_path),
                label: file_label(&entry_path),
                kind: WorkspaceTreeKind::MarkdownFile(entry_path),
                children: Vec::new(),
                loaded: true,
            });
        }
    }

    children.sort_by(|left, right| {
        let left_dir = matches!(left.kind, WorkspaceTreeKind::Directory(_));
        let right_dir = matches!(right.kind, WorkspaceTreeKind::Directory(_));
        right_dir
            .cmp(&left_dir)
            .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
    });

    Ok((
        WorkspaceTreeNode {
            id: file_node_id(path),
            label: file_label(path),
            kind: WorkspaceTreeKind::Directory(path.to_path_buf()),
            children,
            loaded: true,
        },
        truncated,
    ))
}

/// 延迟读取展开目录的直接子项，并更新原树节点。
fn load_workspace_directory(
    node: &mut WorkspaceTreeNode,
    target_id: &str,
    path: &Path,
    depth: usize,
) -> Option<bool> {
    if node.id == target_id {
        if node.loaded {
            return None;
        }
        match scan_workspace_dir_at(path, depth, false, WORKSPACE_SCAN_MAX_ENTRIES) {
            Ok((scanned, truncated)) => {
                node.children = scanned.children;
                node.loaded = true;
                return Some(truncated);
            }
            Err(_) => return None,
        }
    }
    for child in &mut node.children {
        if let Some(truncated) = load_workspace_directory(child, target_id, path, depth) {
            return Some(truncated);
        }
    }
    None
}

/// 取路径的文件名作为节点展示标签。
fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// 按路径生成文件节点的稳定标识。
fn file_node_id(path: &Path) -> String {
    format!("file:{}", path.to_string_lossy())
}

/// 按视口宽度计算工作区面板宽度（含上下限夹取）。
pub(super) fn workspace_panel_width_for_viewport(viewport_width: f32) -> f32 {
    let target = viewport_width * WORKSPACE_TARGET_RATIO;
    target.clamp(WORKSPACE_MIN_WIDTH, WORKSPACE_MAX_WIDTH)
}

/// 把用户拖拽宽度夹取到允许的手动范围内。
pub(super) fn clamp_workspace_panel_resize_width(width: f32) -> f32 {
    width.clamp(
        WORKSPACE_PANEL_RESIZE_MIN_WIDTH,
        WORKSPACE_PANEL_RESIZE_MAX_WIDTH,
    )
}

/// 裁剪大纲中已不存在节点的展开与选中状态。
fn prune_outline_state(workspace: &mut WorkspaceState, outline: &[WorkspaceTreeNode]) {
    let mut current_ids = HashSet::new();
    collect_node_ids(outline, &mut current_ids);
    workspace
        .expanded
        .retain(|id| !is_outline_node_id(id) || current_ids.contains(id));

    if matches!(
        &workspace.selected,
        Some(WorkspaceSelection::Outline(id)) if !current_ids.contains(id)
    ) {
        workspace.selected = None;
    }
}

/// 收集大纲树中全部节点的标识。
fn collect_node_ids(nodes: &[WorkspaceTreeNode], ids: &mut HashSet<String>) {
    for node in nodes {
        ids.insert(node.id.clone());
        collect_node_ids(&node.children, ids);
    }
}

/// 首次打开大纲时展开所有含子标题的节点。
fn expand_outline_nodes(nodes: &[WorkspaceTreeNode], expanded: &mut HashSet<String>) {
    for node in nodes {
        if !node.children.is_empty() {
            expanded.insert(node.id.clone());
            expand_outline_nodes(&node.children, expanded);
        }
    }
}

/// 判断标识是否为大纲节点标识。
fn is_outline_node_id(id: &str) -> bool {
    id.starts_with("outline:")
}

/// 在大纲树中按标识查找标题源码行号。
fn find_outline_line(nodes: &[WorkspaceTreeNode], id: &str) -> Option<usize> {
    for node in nodes {
        if node.id == id {
            if let WorkspaceTreeKind::Heading { line, .. } = node.kind {
                return Some(line);
            }
            return None;
        }
        if let Some(line) = find_outline_line(&node.children, id) {
            return Some(line);
        }
    }
    None
}

/// 从 Markdown 源码解析标题大纲树（跳过围栏代码块内标题）。
fn build_outline_tree(markdown: &str) -> Vec<WorkspaceTreeNode> {
    let mut roots = Vec::new();
    let mut stack: Vec<(u8, Vec<usize>)> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let lines = markdown.lines().collect::<Vec<_>>();

    for (line_index, line) in lines.iter().copied().enumerate() {
        let trimmed = line.trim_start();
        if let Some((marker, len)) = fence {
            if is_closing_fence(trimmed, marker, len) {
                fence = None;
            }
            continue;
        }

        if let Some(next_fence) = opening_fence(trimmed) {
            fence = Some(next_fence);
            continue;
        }

        if let Some((level, title)) = BlockKind::parse_heading_line(line) {
            push_outline_heading(&mut roots, &mut stack, line_index, level, title);
            continue;
        }

        // Setext 标题的锚点是标题文字行；下划线行本身不进入大纲。
        if let Some(level) = BlockKind::parse_setext_rule(trimmed)
            && let Some(title_line) = line_index
                .checked_sub(1)
                .and_then(|previous| lines.get(previous).copied())
                .filter(|previous| is_setext_title_line(previous))
        {
            push_outline_heading(
                &mut roots,
                &mut stack,
                line_index - 1,
                level,
                title_line.trim().to_string(),
            );
        }
    }

    roots
}

/// Setext 下划线只能修饰普通段落文字，不能把标题、围栏或分隔线误作标题。
fn is_setext_title_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    !trimmed.is_empty()
        && BlockKind::parse_heading_line(line).is_none()
        && BlockKind::parse_setext_rule(trimmed).is_none()
        && opening_fence(trimmed).is_none()
}

/// 把标题按层级插入大纲树，并保留标题源码行号。
fn push_outline_heading(
    roots: &mut Vec<WorkspaceTreeNode>,
    stack: &mut Vec<(u8, Vec<usize>)>,
    line: usize,
    level: u8,
    title: String,
) {
    while stack
        .last()
        .is_some_and(|(parent_level, _)| *parent_level >= level)
    {
        stack.pop();
    }

    let node = WorkspaceTreeNode {
        id: format!("outline:{line}"),
        label: title,
        kind: WorkspaceTreeKind::Heading { line, level },
        children: Vec::new(),
        loaded: true,
    };

    let siblings = if let Some((_, parent_path)) = stack.last() {
        children_at_path_mut(roots, parent_path)
    } else {
        roots
    };
    siblings.push(node);

    let mut node_path = stack
        .last()
        .map(|(_, path)| path.clone())
        .unwrap_or_default();
    node_path.push(siblings.len() - 1);
    stack.push((level, node_path));
}

/// 按下标路径取大纲树中某节点的子节点列表。
fn children_at_path_mut<'a>(
    nodes: &'a mut Vec<WorkspaceTreeNode>,
    path: &[usize],
) -> &'a mut Vec<WorkspaceTreeNode> {
    let mut current = nodes;
    for &index in path {
        current = &mut current[index].children;
    }
    current
}

/// 解析行首的围栏起始标记（至少三个反引号或波浪线）。
fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|ch| *ch == marker).count();
    (len >= 3).then_some((marker, len))
}

/// 判断该行是否为匹配的围栏结束标记。
fn is_closing_fence(trimmed: &str, marker: char, len: usize) -> bool {
    let count = trimmed.chars().take_while(|ch| *ch == marker).count();
    count >= len && trimmed[count..].trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::{
        WORKSPACE_PANEL_RESIZE_MAX_WIDTH, WORKSPACE_PANEL_RESIZE_MIN_WIDTH,
        WORKSPACE_SCAN_MAX_DEPTH, WORKSPACE_SCAN_MAX_ENTRIES, WorkspaceSelection, WorkspaceState,
        WorkspaceTreeKind, WorkspaceTreeNode, build_outline_tree,
        clamp_workspace_panel_resize_width, collect_file_kinds, file_tree_item, find_outline_line,
        load_workspace_directory, outline_tree_item, prune_outline_state, scan_workspace_dir,
        scan_workspace_dir_at, workspace_panel_width_for_viewport,
    };
    use std::collections::{BTreeMap, HashSet};
    use std::fs;
    use std::path::PathBuf;
    use std::rc::Rc;

    use rgpui::{AppContext, TestAppContext};

    use super::super::Editor;
    use crate::components::InlineTextTree;
    use crate::i18n::I18nManager;

    #[test]
    fn workspace_scan_keeps_dirs_and_md_files_only() {
        let root =
            std::env::temp_dir().join(format!("rumark-workspace-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("nested")).expect("create dirs");
        fs::write(root.join("a.md"), "a").expect("write md");
        fs::write(root.join("a.txt"), "ignored").expect("write txt");
        fs::write(root.join("nested").join("b.md"), "b").expect("write nested md");

        let (mut tree, _truncated) = scan_workspace_dir(&root).expect("scan tree");
        let labels = tree
            .children
            .iter()
            .map(|node| node.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, vec!["nested", "a.md"]);
        assert!(matches!(
            tree.children[0].kind,
            WorkspaceTreeKind::Directory(_)
        ));
        assert!(matches!(
            tree.children[1].kind,
            WorkspaceTreeKind::MarkdownFile(_)
        ));
        assert!(!tree.children[0].loaded, "子目录首次扫描时保持未加载");
        assert!(
            file_tree_item(&tree, &HashSet::new()).children[0].is_folder(),
            "未扫描子目录仍应显示为可展开目录"
        );

        let nested_path = root.join("nested");
        let nested_id = super::file_node_id(&nested_path);
        assert_eq!(
            load_workspace_directory(&mut tree, &nested_id, &nested_path, 1),
            Some(false)
        );
        assert!(tree.children[0].loaded);
        assert_eq!(tree.children[0].children[0].label, "b.md");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_scan_ignores_vcs_and_build_directories() {
        let root =
            std::env::temp_dir().join(format!("rumark-ignore-test-{}", uuid::Uuid::new_v4()));
        for dir in [".git", "node_modules", "target", "dist", ".venv"] {
            fs::create_dir_all(root.join(dir)).expect("create ignored dir");
            fs::write(root.join(dir).join("hidden.md"), "x").expect("write hidden md");
        }
        fs::create_dir_all(root.join("docs")).expect("create docs");
        fs::write(root.join("docs").join("keep.md"), "x").expect("write nested md");
        fs::write(root.join("visible.md"), "x").expect("write root md");

        let (tree, _truncated) = scan_workspace_dir(&root).expect("scan tree");
        let labels = tree
            .children
            .iter()
            .map(|node| node.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels, vec!["docs", "visible.md"]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_scan_stops_at_depth_limit() {
        let root = std::env::temp_dir().join(format!("rumark-depth-test-{}", uuid::Uuid::new_v4()));
        let mut deep = root.clone();
        for level in 0..=WORKSPACE_SCAN_MAX_DEPTH + 2 {
            deep.push(format!("d{level}"));
        }
        fs::create_dir_all(&deep).expect("create deep dirs");
        fs::write(deep.join("too-deep.md"), "x").expect("write deep md");

        let (tree, _truncated) = scan_workspace_dir(&root).expect("scan root");
        assert_eq!(tree.children.len(), 1);
        assert!(!tree.children[0].loaded, "深层目录不应在初次扫描时遍历");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_scan_degrades_on_unreadable_child_dir() {
        let root =
            std::env::temp_dir().join(format!("rumark-degrade-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create root");
        let missing = root.join("gone");

        let (node, _) = scan_workspace_dir_at(&missing, 1, false, WORKSPACE_SCAN_MAX_ENTRIES)
            .expect("子目录不可读应降级为空节点，而不是整树失败");
        assert!(node.children.is_empty());
        assert!(matches!(node.kind, WorkspaceTreeKind::Directory(_)));
        assert!(
            scan_workspace_dir_at(&missing, 0, true, WORKSPACE_SCAN_MAX_ENTRIES).is_err(),
            "根目录不可读仍应报错给 UI"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn outline_tree_skips_headings_inside_fenced_code() {
        let outline = build_outline_tree(
            "# Root\n\n```md\n# ignored\n```\n\n## Child\n\n### Grandchild\n\n# Next",
        );

        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].label, "Root");
        assert_eq!(outline[0].children[0].label, "Child");
        assert_eq!(outline[0].children[0].children[0].label, "Grandchild");
        assert_eq!(outline[1].label, "Next");
    }

    #[test]
    fn outline_expansion_state_is_not_auto_populated_and_prunes_stale_ids() {
        let outline = build_outline_tree("# Root\n\n## Child\n\n# Next");
        let mut fresh = WorkspaceState::default();
        prune_outline_state(&mut fresh, &outline);
        assert!(fresh.expanded.is_empty());

        let mut existing = WorkspaceState::default();
        existing.expanded.insert("outline:0".to_string());
        existing.expanded.insert("outline:999".to_string());
        existing
            .expanded
            .insert("workspace-dir:C:/docs".to_string());
        existing.selected = Some(WorkspaceSelection::Outline("outline:999".to_string()));

        prune_outline_state(&mut existing, &outline);

        assert!(
            existing.expanded.contains("outline:0"),
            "expanded: {:?}",
            existing.expanded
        );
        assert!(
            existing.expanded.contains("workspace-dir:C:/docs"),
            "expanded: {:?}",
            existing.expanded
        );
        assert!(
            !existing.expanded.contains("outline:999"),
            "expanded: {:?}",
            existing.expanded
        );
        assert_eq!(existing.selected, None);
    }

    #[test]
    fn outline_tree_items_carry_expanded_flags() {
        let outline = build_outline_tree("# Root\n\n## Child\n\n# Next");
        assert_eq!(outline.len(), 2);

        let mut expanded = HashSet::new();
        expanded.insert("outline:0".to_string());

        let items = outline
            .iter()
            .map(|node| outline_tree_item(node, &expanded))
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 2);
        // 有子节点的标题按文件夹处理（含箭头），展开态来自工作区集合。
        assert!(items[0].is_folder());
        assert!(items[0].is_expanded());
        assert_eq!(items[0].children.len(), 1);
        // 叶子标题无箭头、未展开。
        assert!(!items[1].is_folder());
        assert!(!items[1].is_expanded());
        assert_eq!(items[0].children[0].label, "Child");
    }

    #[test]
    fn find_outline_line_resolves_nested_heading_ids() {
        let outline = build_outline_tree("# Root\n\n## Child\n\n# Next");
        assert_eq!(find_outline_line(&outline, "outline:0"), Some(0));
        assert_eq!(find_outline_line(&outline, "outline:2"), Some(2));
        assert_eq!(find_outline_line(&outline, "outline:4"), Some(4));
        assert_eq!(find_outline_line(&outline, "outline:999"), None);
    }

    #[test]
    fn workspace_panel_width_uses_ratio_with_bounds() {
        assert_eq!(workspace_panel_width_for_viewport(1000.0), 240.0);
        assert_eq!(workspace_panel_width_for_viewport(2000.0), 300.0);
        assert_eq!(workspace_panel_width_for_viewport(4000.0), 360.0);
    }

    #[test]
    fn workspace_panel_resize_width_clamps_to_manual_range() {
        assert_eq!(
            clamp_workspace_panel_resize_width(10.0),
            WORKSPACE_PANEL_RESIZE_MIN_WIDTH
        );
        assert_eq!(
            clamp_workspace_panel_resize_width(10000.0),
            WORKSPACE_PANEL_RESIZE_MAX_WIDTH
        );
        assert_eq!(clamp_workspace_panel_resize_width(300.0), 300.0);
    }

    #[test]
    fn workspace_panel_resize_drag_delta_applies_from_start() {
        // 拖拽增量 = 起始宽度 + 指针位移，再夹取到手动范围。
        let start_width = 280.0;
        let start_x = 280.0;
        let dragged = clamp_workspace_panel_resize_width(start_width + (340.0 - start_x));
        assert_eq!(dragged, 340.0);
        let dragged_left = clamp_workspace_panel_resize_width(start_width + (100.0 - start_x));
        assert_eq!(dragged_left, WORKSPACE_PANEL_RESIZE_MIN_WIDTH);
    }

    #[test]
    fn file_tree_items_carry_expanded_flags_and_kind_map() {
        let root = WorkspaceTreeNode {
            id: "file:/docs".to_string(),
            label: "docs".to_string(),
            kind: WorkspaceTreeKind::Directory(PathBuf::from("/docs")),
            children: vec![
                WorkspaceTreeNode {
                    id: "file:/docs/empty".to_string(),
                    label: "empty".to_string(),
                    kind: WorkspaceTreeKind::Directory(PathBuf::from("/docs/empty")),
                    children: Vec::new(),
                    loaded: true,
                },
                WorkspaceTreeNode {
                    id: "file:/docs/a.md".to_string(),
                    label: "a.md".to_string(),
                    kind: WorkspaceTreeKind::MarkdownFile(PathBuf::from("/docs/a.md")),
                    children: Vec::new(),
                    loaded: true,
                },
            ],
            loaded: true,
        };
        let mut expanded = HashSet::new();
        expanded.insert("file:/docs".to_string());

        let item = file_tree_item(&root, &expanded);
        assert!(item.is_expanded());
        assert!(item.is_folder());
        assert_eq!(item.children.len(), 2);
        // 空目录无子节点即无箭头（与旧自研渲染一致），未展开。
        assert!(!item.children[0].is_expanded());
        assert!(!item.children[0].is_folder());

        let mut kinds = BTreeMap::new();
        collect_file_kinds(&root, &mut kinds);
        assert_eq!(kinds.len(), 3);
        // 空目录靠种类映射正确识别（框架按子节点判空会误判为文件）。
        assert!(matches!(
            kinds["file:/docs/empty"],
            WorkspaceTreeKind::Directory(_)
        ));
        assert!(matches!(
            kinds["file:/docs/a.md"],
            WorkspaceTreeKind::MarkdownFile(_)
        ));
    }

    #[test]
    fn outline_sync_rebuilds_only_on_content_change() {
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            I18nManager::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
        });
        let editor = cx.new(|cx| Editor::from_markdown(cx, "# Root\n\ntext".to_string(), None));

        editor.update(&mut cx, |editor, cx| {
            editor.sync_workspace_outline(cx);
            assert_eq!(editor.workspace.outline_tree.len(), 1);

            // 手动清空大纲树：内容未变时跳过重建，则应保持为空。
            editor.workspace.outline_tree.clear();
            editor.sync_workspace_outline(cx);
            assert!(
                editor.workspace.outline_tree.is_empty(),
                "内容未变应跳过大纲重建"
            );

            let first = editor.document.visible_blocks()[0].entity.clone();
            first.update(cx, |block, _cx| {
                block
                    .record
                    .set_title(InlineTextTree::plain("Root changed"));
            });
            editor.sync_workspace_outline(cx);
            assert_eq!(editor.workspace.outline_tree.len(), 1, "内容变更应重建大纲");
            assert_eq!(editor.workspace.outline_tree[0].label, "Root changed");
        });
        cx.quit();
    }

    #[test]
    fn workspace_scan_reports_truncation_when_exceeding_max_entries() {
        let root =
            std::env::temp_dir().join(format!("rumark-truncate-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create root");
        for i in 0..3 {
            fs::write(root.join(format!("f{i}.md")), "x").expect("write md");
        }

        // 上限 2、实际 3 个文件：截断，且 children 恰好保留 2 项。
        let (tree, truncated) = scan_workspace_dir_at(&root, 0, true, 2).expect("scan tree");
        assert!(truncated, "超出上限应标记截断");
        assert_eq!(tree.children.len(), 2, "截断后条目数应等于上限");

        // 未超上限不截断。
        let (tree, truncated) = scan_workspace_dir_at(&root, 0, true, 8).expect("scan tree");
        assert!(!truncated, "未超上限不应截断");
        assert_eq!(tree.children.len(), 3);

        // 子目录不在根扫描时遍历，其截断状态留到展开时再报告。
        let nested_root = root.join("nested-root");
        let nested = nested_root.join("nested");
        fs::create_dir_all(&nested).expect("create nested");
        for i in 0..3 {
            fs::write(nested.join(format!("n{i}.md")), "x").expect("write nested md");
        }
        let (tree, truncated) = scan_workspace_dir_at(&nested_root, 0, true, 2).expect("scan tree");
        assert!(!truncated, "未展开的子目录不应参与根目录截断统计");
        assert_eq!(tree.children.len(), 1);
        let (nested_tree, truncated) =
            scan_workspace_dir_at(&nested, 1, false, 2).expect("scan nested tree");
        assert!(truncated, "展开后应报告子目录截断");
        assert_eq!(nested_tree.children.len(), 2);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn switching_document_in_same_dir_reuses_file_tree() {
        let mut cx = TestAppContext::single();
        cx.update(|cx| {
            I18nManager::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
        });
        let root =
            std::env::temp_dir().join(format!("rumark-switch-tree-{}", uuid::Uuid::new_v4()));
        let nested = root.join("nested");
        fs::create_dir_all(&nested).expect("create dirs");
        let a = root.join("a.md");
        let b = root.join("b.md");
        let c = nested.join("c.md");
        fs::write(&a, "a").expect("write a");
        fs::write(&b, "b").expect("write b");
        fs::write(&c, "c").expect("write c");

        let editor = cx.new(|cx| Editor::from_markdown(cx, "x".to_string(), Some(a.clone())));
        editor.update(&mut cx, |editor, cx| {
            editor.workspace.is_open = true;
            editor.sync_workspace_after_document_path_change(cx);
            let initial_tree = editor.workspace.file_kind_map.clone();
            assert_eq!(editor.workspace.root.as_deref(), Some(root.as_path()));

            // 同目录切换：根目录未变，应走快速路径复用文件树（不重新扫描）。
            editor.file_path = Some(b.clone());
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(editor.workspace.root.as_deref(), Some(root.as_path()));
            assert!(
                Rc::ptr_eq(&initial_tree, &editor.workspace.file_kind_map),
                "同目录切换文档不应重建文件树"
            );
            assert_eq!(
                editor.workspace.selected,
                Some(WorkspaceSelection::File(b.clone()))
            );

            // 工作区内切换到子目录文件：保留原根目录与文件树，避免面板缩进子目录。
            editor.file_path = Some(c.clone());
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(editor.workspace.root.as_deref(), Some(root.as_path()));
            assert!(
                Rc::ptr_eq(&initial_tree, &editor.workspace.file_kind_map),
                "工作区内切换子目录文档应复用文件树"
            );
            assert_eq!(
                editor.workspace.selected,
                Some(WorkspaceSelection::File(c.clone()))
            );

            // 打开工作区之外的文件时，再以新文件所在目录作为根目录。
            let outside_root = root.with_file_name(format!(
                "rumark-switch-tree-outside-{}",
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(&outside_root).expect("create outside dir");
            let outside = outside_root.join("outside.md");
            fs::write(&outside, "outside").expect("write outside");
            editor.file_path = Some(outside.clone());
            editor.sync_workspace_after_document_path_change(cx);
            assert_eq!(
                editor.workspace.root.as_deref(),
                Some(outside_root.as_path())
            );
            assert!(
                !Rc::ptr_eq(&initial_tree, &editor.workspace.file_kind_map),
                "切换到工作区外的文档应重建文件树"
            );
            let _ = fs::remove_dir_all(outside_root);
        });
        let _ = fs::remove_dir_all(&root);
        cx.quit();
    }
}
