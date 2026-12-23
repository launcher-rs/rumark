//! 本地版本快照与差异查看。
//!
//! 每次成功保存都按文档留一份内容快照（最多保留 20 份），「文件 → 版本历史」
//! 打开独立窗口：左侧列出保存点，右侧显示选中快照与当前正文的逐行差异，
//! 可一键把快照恢复进编辑器（恢复后标记为未保存，便于确认后再存）。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rgpui::components::Select;
use rgpui::input_ui::{Input, InputState};
use rgpui::prelude::FluentBuilder as _;
use rgpui::title_bar::TitleBar;
use rgpui::*;

use super::Editor;
use crate::atomic_file::write_text;
use crate::config::RumarkConfigDirs;
use crate::i18n::I18nManager;
use crate::theme::{ThemeDimensions, ThemeTypography};

/// 每个文档保留的快照数。
const MAX_SNAPSHOTS: usize = 20;
/// 快照的最长保留时间（天）：过期快照在下次保存时清理。
const MAX_SNAPSHOT_AGE_DAYS: u64 = 30;
/// 差异计算的行数上限：超过时退化为整段替换，避免 O(n·m) 表撑爆内存。
const MAX_DIFF_LINES: usize = 1200;

/// 快照保留策略（偏好设置可自定义）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotRetention {
    /// 是否记录快照。
    pub(crate) enabled: bool,
    /// 每个文档最多保留的份数。
    pub(crate) max_count: usize,
    /// 最长保留天数。
    pub(crate) max_age_days: u64,
}

impl Default for SnapshotRetention {
    fn default() -> Self {
        Self {
            enabled: true,
            max_count: MAX_SNAPSHOTS,
            max_age_days: MAX_SNAPSHOT_AGE_DAYS,
        }
    }
}

impl SnapshotRetention {
    /// 从应用偏好读取（读盘失败时用默认策略）。
    pub(crate) fn from_preferences() -> Self {
        let Ok(preferences) = crate::config::read_app_preferences() else {
            return Self::default();
        };
        Self {
            enabled: preferences.snapshot_enabled,
            max_count: (preferences.snapshot_max_count as usize).clamp(5, 100),
            max_age_days: u64::from(preferences.snapshot_max_age_days).clamp(1, 365),
        }
    }
}

/// 一个保存点快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotEntry {
    /// 快照文件路径。
    pub(crate) path: PathBuf,
    /// 创建时间（Unix 毫秒）。
    pub(crate) millis: u64,
    /// 首行摘要（列表展示）。
    pub(crate) preview: String,
}

/// 相对当前时间的粗粒度时间差（界面按语言包映射文案，无时区依赖）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapshotAge {
    JustNow,
    Minutes(u64),
    Hours(u64),
    Days(u64),
}

/// 计算快照相对现在的时间差。
pub(crate) fn snapshot_age(then_millis: u64, now_millis: u64) -> SnapshotAge {
    let elapsed_minutes = now_millis.saturating_sub(then_millis) / 60_000;
    if elapsed_minutes < 1 {
        SnapshotAge::JustNow
    } else if elapsed_minutes < 60 {
        SnapshotAge::Minutes(elapsed_minutes)
    } else if elapsed_minutes < 60 * 24 {
        SnapshotAge::Hours(elapsed_minutes / 60)
    } else {
        SnapshotAge::Days(elapsed_minutes / (60 * 24))
    }
}

/// 当前 Unix 毫秒时间。
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// 文档路径对应的稳定目录名（FNV-1a；Windows 路径不区分大小写，统一小写）。
fn document_key(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// 该文档的快照目录。
fn document_dir(dirs: &RumarkConfigDirs, document: &Path) -> PathBuf {
    dirs.snapshots_dir().join(document_key(document))
}

/// 读取快照的首行摘要。
fn snapshot_preview(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let line = line.trim_start_matches('#').trim();
    line.chars().take(80).collect()
}

/// 列出文档的全部快照（新到旧）。
pub(crate) fn list_snapshots(dirs: &RumarkConfigDirs, document: &Path) -> Vec<SnapshotEntry> {
    let Ok(entries) = std::fs::read_dir(document_dir(dirs, document)) else {
        return Vec::new();
    };
    let mut snapshots: Vec<SnapshotEntry> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path
                .extension()
                .is_none_or(|ext| !ext.eq_ignore_ascii_case("md"))
            {
                return None;
            }
            let millis = path.file_stem()?.to_string_lossy().parse::<u64>().ok()?;
            Some(SnapshotEntry {
                preview: snapshot_preview(&path),
                path,
                millis,
            })
        })
        .collect();
    snapshots.sort_by_key(|entry| std::cmp::Reverse(entry.millis));
    snapshots
}

/// 读取快照内容。
pub(crate) fn read_snapshot(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// 工作区里留有快照的文档。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotDocument {
    pub(crate) path: PathBuf,
    pub(crate) count: usize,
    /// 最新一份快照的时间（Unix 毫秒）。
    pub(crate) latest_millis: u64,
}

/// 扫描工作区，列出所有留有快照的 Markdown 文档（按最新快照时间倒序）。
///
/// 快照目录以路径哈希命名，只能由现存文件反查；已删除文件的快照
/// 不在列表里，需要「清空全部快照」清理。
pub(crate) fn workspace_snapshot_documents(
    dirs: &RumarkConfigDirs,
    root: &Path,
) -> Vec<SnapshotDocument> {
    let mut documents: Vec<SnapshotDocument> = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .build();
    for entry in walker.flatten() {
        let path = entry.path();
        if !path.is_file()
            || !path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let snapshots = list_snapshots(dirs, path);
        if let Some(latest) = snapshots.first() {
            documents.push(SnapshotDocument {
                path: path.to_path_buf(),
                count: snapshots.len(),
                latest_millis: latest.millis,
            });
        }
    }
    documents.sort_by_key(|document| std::cmp::Reverse(document.latest_millis));
    documents
}

/// 删除某个文档的全部快照（例如文件含有敏感内容）。
pub(crate) fn delete_document_snapshots(
    dirs: &RumarkConfigDirs,
    document: &Path,
) -> std::io::Result<()> {
    match std::fs::remove_dir_all(document_dir(dirs, document)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// 清空所有快照（包括已删除文件遗留的快照）。
pub(crate) fn delete_all_snapshots(dirs: &RumarkConfigDirs) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dirs.snapshots_dir()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// 为文档记录一份保存点快照：内容与最新快照相同则不重复记录；
/// 超出数量上限或保留期的旧快照会被清理。
pub(crate) fn save_snapshot(
    dirs: &RumarkConfigDirs,
    document: &Path,
    content: &str,
    retention: SnapshotRetention,
) -> Option<PathBuf> {
    if !retention.enabled || content.trim().is_empty() {
        return None;
    }
    let dir = document_dir(dirs, document);
    std::fs::create_dir_all(&dir).ok()?;
    let existing = list_snapshots(dirs, document);
    if let Some(latest) = existing.first()
        && read_snapshot(&latest.path).as_deref() == Some(content)
    {
        return None;
    }
    let millis = now_millis().max(
        existing
            .first()
            .map(|entry| entry.millis + 1)
            .unwrap_or_default(),
    );
    let path = dir.join(format!("{millis}.md"));
    write_text(&path, content).ok()?;
    // 保留策略：最多 max_count 份，且不超过 max_age_days 天。
    let cutoff = millis.saturating_sub(retention.max_age_days * 86_400_000);
    for (index, stale) in existing.iter().enumerate() {
        if index + 1 >= retention.max_count || stale.millis < cutoff {
            let _ = std::fs::remove_file(&stale.path);
        }
    }
    Some(path)
}

/// 差异行种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffLineKind {
    Same,
    Added,
    Removed,
}

/// 一行差异。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiffLine {
    pub(crate) kind: DiffLineKind,
    pub(crate) text: String,
}

/// 逐行差异（旧文本 → 新文本），用最长公共子序列对齐。
pub(crate) fn line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    if old_lines.len() > MAX_DIFF_LINES || new_lines.len() > MAX_DIFF_LINES {
        let mut lines = Vec::new();
        lines.extend(old_lines.iter().map(|line| DiffLine {
            kind: DiffLineKind::Removed,
            text: (*line).to_string(),
        }));
        lines.extend(new_lines.iter().map(|line| DiffLine {
            kind: DiffLineKind::Added,
            text: (*line).to_string(),
        }));
        return lines;
    }
    // 从后往前填 LCS 长度表，再正向回溯输出。
    let mut table = vec![vec![0u32; new_lines.len() + 1]; old_lines.len() + 1];
    for i in (0..old_lines.len()).rev() {
        for j in (0..new_lines.len()).rev() {
            table[i][j] = if old_lines[i] == new_lines[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let mut lines = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < old_lines.len() && j < new_lines.len() {
        if old_lines[i] == new_lines[j] {
            lines.push(DiffLine {
                kind: DiffLineKind::Same,
                text: old_lines[i].to_string(),
            });
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            lines.push(DiffLine {
                kind: DiffLineKind::Removed,
                text: old_lines[i].to_string(),
            });
            i += 1;
        } else {
            lines.push(DiffLine {
                kind: DiffLineKind::Added,
                text: new_lines[j].to_string(),
            });
            j += 1;
        }
    }
    lines.extend(old_lines[i..].iter().map(|line| DiffLine {
        kind: DiffLineKind::Removed,
        text: (*line).to_string(),
    }));
    lines.extend(new_lines[j..].iter().map(|line| DiffLine {
        kind: DiffLineKind::Added,
        text: (*line).to_string(),
    }));
    lines
}

/// 版本历史窗口：保存点列表 + 与当前正文的差异 + 恢复。
pub(crate) struct VersionHistoryWindow {
    editor: WeakEntity<Editor>,
    document_path: PathBuf,
    current_text: String,
    snapshots: Vec<SnapshotEntry>,
    selected: Option<usize>,
    diff: Vec<DiffLine>,
    now_millis: u64,
    focus_handle: FocusHandle,
    error: Option<String>,
    /// 工作区内有快照的文档（切换查看用，含当前文档）。
    documents: Vec<SnapshotDocument>,
    /// 编辑器当前打开的文档：只有它允许「恢复此版本」。
    editor_document: Option<PathBuf>,
    /// 等待二次确认的删除操作。
    confirm_delete: Option<ConfirmDelete>,
    /// 差异视图中被勾选的行（可单独复制，不必恢复整个快照）。
    selected_lines: std::collections::BTreeSet<usize>,
    /// 快照原文（只读多行输入框：可自由选择与复制）。
    content_input: Entity<InputState>,
    /// 内容框已同步到的快照下标（渲染时按需刷新）。
    content_synced: Option<usize>,
    /// 右侧视图模式：差异 / 原文。
    view_mode: HistoryViewMode,
}

/// 右侧内容视图：差异或快照原文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryViewMode {
    Diff,
    Content,
}

/// 需要二次确认的删除范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmDelete {
    /// 当前文档的全部快照。
    Document,
    /// 所有快照（含已删除文件遗留的）。
    All,
}

impl VersionHistoryWindow {
    fn new(
        editor: WeakEntity<Editor>,
        document_path: PathBuf,
        current_text: String,
        workspace_root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 只读多行输入框：保留普通编辑器的选择 / 复制能力，但不能改内容。
        let content_input = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .read_only(true)
                .submit_on_enter(false)
        });
        let snapshots = RumarkConfigDirs::from_system()
            .map(|dirs| list_snapshots(&dirs, &document_path))
            .unwrap_or_default();
        let selected = (!snapshots.is_empty()).then_some(0);
        let mut documents = workspace_root
            .as_deref()
            .and_then(|root| {
                RumarkConfigDirs::from_system()
                    .ok()
                    .map(|dirs| workspace_snapshot_documents(&dirs, root))
            })
            .unwrap_or_default();
        // 当前文档始终在列表里（即使还没有快照）。
        if !documents
            .iter()
            .any(|document| document.path == document_path)
        {
            documents.insert(
                0,
                SnapshotDocument {
                    path: document_path.clone(),
                    count: snapshots.len(),
                    latest_millis: snapshots.first().map(|entry| entry.millis).unwrap_or(0),
                },
            );
        }
        let mut panel = Self {
            editor,
            document_path: document_path.clone(),
            current_text,
            snapshots,
            selected,
            diff: Vec::new(),
            now_millis: now_millis(),
            focus_handle: cx.focus_handle(),
            error: None,
            documents,
            editor_document: Some(document_path),
            confirm_delete: None,
            selected_lines: std::collections::BTreeSet::new(),
            content_input,
            content_synced: None,
            view_mode: HistoryViewMode::Diff,
        };
        panel.refresh_diff();
        panel
    }

    /// 重新加载当前文档的快照并刷新差异。
    fn reload_snapshots(&mut self) {
        self.snapshots = RumarkConfigDirs::from_system()
            .map(|dirs| list_snapshots(&dirs, &self.document_path))
            .unwrap_or_default();
        self.selected = (!self.snapshots.is_empty()).then_some(0);
        self.refresh_diff();
    }

    /// 切换查看另一个文档的历史。
    fn select_document(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(index) else {
            return;
        };
        let path = document.path.clone();
        self.document_path = path.clone();
        self.current_text = if self.editor_document.as_deref() == Some(path.as_path()) {
            self.editor
                .read_with(cx, |editor, cx| editor.serialized_document_text(cx))
                .unwrap_or_default()
        } else {
            std::fs::read_to_string(&path).unwrap_or_default()
        };
        self.reload_snapshots();
        cx.notify();
    }

    /// 在系统中打开快照目录（不存在时先创建），便于手动处理遗留备份。
    fn open_snapshot_folder(&mut self, cx: &mut Context<Self>) {
        let Ok(dirs) = RumarkConfigDirs::from_system() else {
            return;
        };
        let folder = dirs.snapshots_dir();
        let _ = std::fs::create_dir_all(&folder);
        open_directory(&folder);
        cx.notify();
    }

    /// 请求删除前的二次确认。
    fn request_delete(&mut self, scope: ConfirmDelete, cx: &mut Context<Self>) {
        self.confirm_delete = Some(scope);
        cx.notify();
    }

    /// 执行已确认的删除。
    fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        match self.confirm_delete.take() {
            Some(ConfirmDelete::Document) => self.delete_document_history(cx),
            Some(ConfirmDelete::All) => self.delete_all_history(cx),
            None => {}
        }
        cx.notify();
    }

    /// 取消删除。
    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = None;
        cx.notify();
    }

    /// 删除当前文档的全部快照。
    fn delete_document_history(&mut self, cx: &mut Context<Self>) {
        if let Ok(dirs) = RumarkConfigDirs::from_system() {
            let _ = delete_document_snapshots(&dirs, &self.document_path);
        }
        if let Some(document) = self
            .documents
            .iter_mut()
            .find(|document| document.path == self.document_path)
        {
            document.count = 0;
            document.latest_millis = 0;
        }
        self.reload_snapshots();
        cx.notify();
    }

    /// 清空所有快照（包括已删除文件遗留的备份）。
    fn delete_all_history(&mut self, cx: &mut Context<Self>) {
        if let Ok(dirs) = RumarkConfigDirs::from_system() {
            let _ = delete_all_snapshots(&dirs);
        }
        for document in &mut self.documents {
            document.count = 0;
            document.latest_millis = 0;
        }
        self.reload_snapshots();
        cx.notify();
    }

    /// 按选中项重算与当前正文的差异（行选择随之清空，内容框待下次渲染刷新）。
    fn refresh_diff(&mut self) {
        self.selected_lines.clear();
        self.content_synced = None;
        self.diff = match self.selected.and_then(|index| self.snapshots.get(index)) {
            Some(entry) => read_snapshot(&entry.path)
                .map(|text| line_diff(&text, &self.current_text))
                .unwrap_or_default(),
            None => Vec::new(),
        };
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.snapshots.len() {
            self.selected = Some(index);
            self.refresh_diff();
            cx.notify();
        }
    }

    /// 切换差异行选中状态。
    fn toggle_line(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.selected_lines.remove(&index) {
            self.selected_lines.insert(index);
        }
        cx.notify();
    }

    /// 复制勾选的差异行（纯文本，不带 +/- 前缀）。
    fn copy_selected_lines(&mut self, cx: &mut Context<Self>) {
        let text = self
            .selected_lines
            .iter()
            .filter_map(|index| self.diff.get(*index))
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// 复制选中快照内容到剪贴板。
    fn copy_selected(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self
            .selected
            .and_then(|index| self.snapshots.get(index))
            .and_then(|entry| read_snapshot(&entry.path))
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// 删除选中快照并刷新列表与差异。
    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        let Some(entry) = self.snapshots.get(index) else {
            return;
        };
        let _ = std::fs::remove_file(&entry.path);
        self.snapshots.remove(index);
        self.selected = (!self.snapshots.is_empty()).then_some(index.min(self.snapshots.len() - 1));
        self.refresh_diff();
        cx.notify();
    }

    /// 把选中快照恢复进编辑器（标记为未保存，用户确认后自行保存）。
    ///
    /// 只有当前编辑器打开的文档允许恢复；浏览其他文档时按钮禁用。
    fn restore_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_document.as_deref() != Some(self.document_path.as_path()) {
            return;
        }
        let text = self
            .selected
            .and_then(|index| self.snapshots.get(index))
            .and_then(|entry| read_snapshot(&entry.path));
        let Some(text) = text else {
            return;
        };
        let restored = self.editor.update(cx, |editor, cx| {
            editor.replace_document_from_markdown(text, None, cx);
            editor.mark_dirty(cx);
        });
        match restored {
            Ok(()) => window.remove_window(),
            Err(err) => {
                self.error = Some(err.to_string());
                cx.notify();
            }
        }
    }
}

impl Render for VersionHistoryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx).clone();
        let i18n = cx.global::<I18nManager>().snapshot();
        let t = &ThemeTypography::DEFAULT;
        let d = &ThemeDimensions::DEFAULT;
        let file_name = self
            .document_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let window_title = format!(
            "{} - {}",
            i18n.t("win_app_name", &[]),
            i18n.t("version_history_title", &[])
        );
        window.set_window_title(&window_title);

        // 按需把选中快照原文同步到只读内容框（可自由选择复制）。
        if self.content_synced != self.selected {
            let text = self
                .selected
                .and_then(|index| self.snapshots.get(index))
                .and_then(|entry| read_snapshot(&entry.path))
                .unwrap_or_default();
            let input = self.content_input.clone();
            input.update(cx, |state, cx| state.set_value(&text, window, cx));
            self.content_synced = self.selected;
        }

        let age_label = |millis: u64| -> String {
            match snapshot_age(millis, self.now_millis) {
                SnapshotAge::JustNow => i18n.t("version_age_just_now", &[]),
                SnapshotAge::Minutes(count) => {
                    i18n.t("version_age_minutes", &[("count", &count.to_string())])
                }
                SnapshotAge::Hours(count) => {
                    i18n.t("version_age_hours", &[("count", &count.to_string())])
                }
                SnapshotAge::Days(count) => {
                    i18n.t("version_age_days", &[("count", &count.to_string())])
                }
            }
        };

        let rows: Vec<AnyElement> = if self.snapshots.is_empty() {
            vec![
                div()
                    .px(px(8.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("version_history_empty", &[]))
                    .into_any_element(),
            ]
        } else {
            self.snapshots
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let selected = self.selected == Some(index);
                    let row = div()
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|this| this.bg(theme.border))
                        .flex()
                        .flex_col()
                        .gap(px(2.0));
                    let row = if selected { row.bg(theme.muted) } else { row };
                    row.id(("version-snapshot", index))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.foreground)
                                .child(SharedString::from(age_label(entry.millis))),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(SharedString::from(entry.preview.clone())),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)))
                        .into_any_element()
                })
                .collect()
        };

        let diff_rows: Vec<AnyElement> = self
            .diff
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let (prefix, color, background) = match line.kind {
                    DiffLineKind::Same => (" ", theme.foreground, None),
                    DiffLineKind::Added => ("+", theme.success, Some(theme.success.opacity(0.12))),
                    DiffLineKind::Removed => ("-", theme.danger, Some(theme.danger.opacity(0.12))),
                };
                let selected = self.selected_lines.contains(&index);
                let mut row = div()
                    .id(("version-diff", index))
                    .w_full()
                    .px(px(6.0))
                    .text_size(px(12.0))
                    .font_family("Consolas")
                    .text_color(color)
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.muted))
                    .child(SharedString::from(format!("{prefix}{}", line.text)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_line(index, cx)));
                if selected {
                    // 勾选行用选区色覆盖，便于挑出要复制的片段。
                    row = row.bg(theme.selection);
                } else if let Some(background) = background {
                    row = row.bg(background);
                }
                row.into_any_element()
            })
            .collect();

        // 文档切换下拉：工作区内所有留有快照的文档（含当前文档）。
        let document_labels: Vec<SharedString> = self
            .documents
            .iter()
            .map(|document| {
                let name = document
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| document.path.display().to_string());
                SharedString::from(format!("{name} · {}", document.count))
            })
            .collect();
        let selected_document = self
            .documents
            .iter()
            .position(|document| document.path == self.document_path);
        let entity = cx.entity();
        let document_select = Select::new(document_labels)
            .id("version-document-select")
            .selected(selected_document)
            .w_full()
            .on_change(move |index, _, _, cx| {
                entity.update(cx, |this, cx| this.select_document(index, cx));
            });

        // 只有当前编辑器打开的文档才能恢复到编辑器。
        let can_restore = self.selected.is_some()
            && self.editor_document.as_deref() == Some(self.document_path.as_path());
        let content = div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .key_context("VersionHistory")
            .track_focus(&self.focus_handle)
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .w(px(240.0))
                    .flex_shrink_0()
                    .h_full()
                    .p(px(d.dialog_padding))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .border_r(px(d.dialog_border_width))
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(rgpui::FontWeight::SEMIBOLD)
                            .truncate()
                            .child(SharedString::from(file_name)),
                    )
                    .child(document_select)
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_y_scrollbar()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(rows),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .p(px(d.dialog_padding))
                    .flex()
                    .flex_col()
                    .gap(px(d.dialog_gap))
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("version-view-diff")
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .text_size(px(11.0))
                                    .cursor_pointer()
                                    .when(self.view_mode == HistoryViewMode::Diff, |this| {
                                        this.bg(theme.accent).text_color(theme.accent_foreground)
                                    })
                                    .when(self.view_mode != HistoryViewMode::Diff, |this| {
                                        this.bg(theme.muted).text_color(theme.foreground)
                                    })
                                    .child(i18n.t("version_history_view_diff", &[]))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.view_mode = HistoryViewMode::Diff;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("version-view-content")
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .text_size(px(11.0))
                                    .cursor_pointer()
                                    .when(self.view_mode == HistoryViewMode::Content, |this| {
                                        this.bg(theme.accent).text_color(theme.accent_foreground)
                                    })
                                    .when(self.view_mode != HistoryViewMode::Content, |this| {
                                        this.bg(theme.muted).text_color(theme.foreground)
                                    })
                                    .child(i18n.t("version_history_view_content", &[]))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.view_mode = HistoryViewMode::Content;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(t.dialog_body_size))
                                    .text_color(theme.muted_foreground)
                                    .child(i18n.t("version_history_diff_hint", &[])),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_scrollbar()
                            .flex()
                            .flex_col()
                            .when(self.view_mode == HistoryViewMode::Content, |this| {
                                this.child(Input::new(&self.content_input))
                            })
                            .when(self.view_mode == HistoryViewMode::Diff, |this| {
                                this.children(diff_rows)
                            }),
                    )
                    .when_some(self.error.clone(), |this, error| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .text_color(theme.danger)
                                .child(SharedString::from(error)),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                Button::new("version-history-open-folder")
                                    .label(i18n.t("version_history_open_folder", &[]))
                                    .secondary()
                                    .compact()
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.open_snapshot_folder(cx)),
                                    ),
                            )
                            .child(
                                Button::new("version-history-delete-document")
                                    .label(i18n.t("version_history_delete_document", &[]))
                                    .secondary()
                                    .compact()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.request_delete(ConfirmDelete::Document, cx)
                                    })),
                            )
                            .child(
                                Button::new("version-history-delete-all")
                                    .label(i18n.t("version_history_delete_all", &[]))
                                    .secondary()
                                    .compact()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.request_delete(ConfirmDelete::All, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .gap(px(d.dialog_button_gap))
                            .child(
                                Button::new("version-history-close")
                                    .label(i18n.t("version_history_close", &[]))
                                    .secondary()
                                    .on_click(
                                        cx.listener(|_, _, window, _| window.remove_window()),
                                    ),
                            )
                            .child(
                                Button::new("version-history-copy-lines")
                                    .label(i18n.t("version_history_copy_lines", &[]))
                                    .secondary()
                                    .disabled(self.selected_lines.is_empty())
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.copy_selected_lines(cx)),
                                    ),
                            )
                            .child(
                                Button::new("version-history-copy")
                                    .label(i18n.t("version_history_copy", &[]))
                                    .secondary()
                                    .disabled(!can_restore)
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_selected(cx))),
                            )
                            .child(
                                Button::new("version-history-delete")
                                    .label(i18n.t("version_history_delete", &[]))
                                    .secondary()
                                    .disabled(!can_restore)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.delete_selected(cx)),
                                    ),
                            )
                            .child(
                                Button::new("version-history-restore")
                                    .label(i18n.t("version_history_restore", &[]))
                                    .primary()
                                    .disabled(!can_restore)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.restore_selected(window, cx)
                                    })),
                            ),
                    ),
            );

        // 二次确认：删除快照不可恢复，必须显式确认。
        let confirm_overlay: Option<AnyElement> = self.confirm_delete.map(|scope| {
            let (title, detail) = match scope {
                ConfirmDelete::Document => (
                    i18n.t("version_history_delete_document", &[]),
                    i18n.t("version_history_delete_document_detail", &[]),
                ),
                ConfirmDelete::All => (
                    i18n.t("version_history_delete_all", &[]),
                    i18n.t("version_history_delete_all_detail", &[]),
                ),
            };
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.overlay)
                .child(
                    div()
                        .w(px(420.0))
                        .p(px(d.dialog_padding))
                        .rounded(px(d.dialog_radius))
                        .bg(theme.background)
                        .border(px(d.dialog_border_width))
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .gap(px(d.dialog_gap))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(rgpui::FontWeight::SEMIBOLD)
                                .child(SharedString::from(title)),
                        )
                        .child(
                            div()
                                .text_size(px(t.dialog_body_size))
                                .text_color(theme.muted_foreground)
                                .child(SharedString::from(detail)),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(d.dialog_button_gap))
                                .child(
                                    Button::new("version-confirm-cancel")
                                        .label(i18n.t("pref_cancel", &[]))
                                        .secondary()
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.cancel_delete(cx)),
                                        ),
                                )
                                .child(
                                    Button::new("version-confirm-delete")
                                        .label(i18n.t("version_history_confirm_delete", &[]))
                                        .primary()
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.confirm_delete(cx)),
                                        ),
                                ),
                        ),
                )
                .into_any_element()
        });

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(
                TitleBar::new().child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(d.titlebar_brand_text_size))
                        .line_height(relative(1.0))
                        .font_weight(rgpui::FontWeight::SEMIBOLD)
                        .text_color(theme.button_secondary_foreground)
                        .child(SharedString::from(window_title)),
                ),
            )
            .child(content)
            .children(confirm_overlay)
    }
}

impl Editor {
    /// 打开当前文档的版本历史窗口（未关联文件的文档没有保存点）。
    pub(crate) fn open_version_history(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        let current = self.serialized_document_text(cx);
        // 工作区根（有则用）作为扫描范围，列出所有留有快照的文档。
        let workspace_root = self
            .wiki_link_roots()
            .into_iter()
            .next()
            .or_else(|| path.parent().map(Path::to_path_buf));
        let editor = cx.entity().downgrade();
        let bounds = Bounds::centered(None, size(px(860.0), px(560.0)), cx);
        let handle = cx.open_window(
            crate::app_menu::rumark_window_options(bounds),
            move |window, cx| {
                cx.new(|cx| {
                    VersionHistoryWindow::new(editor, path, current, workspace_root, window, cx)
                })
            },
        );
        if let Ok(handle) = handle {
            handle
                .update(cx, |_, window, _| window.activate_window())
                .ok();
        }
    }
}

/// 在系统文件管理器中打开目录（失败静默）。
fn open_directory(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
    #[cfg(target_os = "android")]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DiffLineKind, SnapshotAge, SnapshotRetention, delete_all_snapshots,
        delete_document_snapshots, document_key, line_diff, list_snapshots, save_snapshot,
        snapshot_age, workspace_snapshot_documents,
    };
    use crate::config::RumarkConfigDirs;
    use std::path::Path;

    #[test]
    fn document_key_is_stable_and_case_insensitive() {
        let a = document_key(Path::new(r"C:\Docs\Note.md"));
        let b = document_key(Path::new("c:/docs/note.md"));
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        assert_ne!(a, document_key(Path::new(r"C:\Docs\Other.md")));
    }

    #[test]
    fn snapshot_age_buckets_are_relative() {
        let now = 1_000_000_000;
        assert_eq!(snapshot_age(now, now), SnapshotAge::JustNow);
        assert_eq!(snapshot_age(now - 5 * 60_000, now), SnapshotAge::Minutes(5));
        assert_eq!(
            snapshot_age(now - 3 * 3_600_000, now),
            SnapshotAge::Hours(3)
        );
        assert_eq!(
            snapshot_age(now - 2 * 86_400_000, now),
            SnapshotAge::Days(2)
        );
    }

    #[test]
    fn diff_reports_added_removed_and_same_lines() {
        let diff = line_diff("a\nb\nc\n", "a\nx\nc\n");
        let kinds: Vec<DiffLineKind> = diff.iter().map(|line| line.kind).collect();
        assert_eq!(
            kinds,
            vec![
                DiffLineKind::Same,
                DiffLineKind::Removed,
                DiffLineKind::Added,
                DiffLineKind::Same,
            ]
        );
        assert_eq!(diff[1].text, "b");
        assert_eq!(diff[2].text, "x");
        assert_eq!(line_diff("", "a\n").len(), 1);
    }

    #[test]
    fn expired_snapshots_are_pruned_on_save() {
        let root =
            std::env::temp_dir().join(format!("rumark-snap-expiry-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(root.join("config"));
        std::fs::create_dir_all(&root).expect("temp dir");
        let document = root.join("note.md");
        std::fs::write(&document, "x").expect("write doc");
        // 造一个 31 天前的快照：超过 30 天保留期。
        let dir = super::document_dir(&dirs, &document);
        std::fs::create_dir_all(&dir).expect("snapshot dir");
        let old = super::now_millis().saturating_sub(31 * 86_400_000);
        std::fs::write(dir.join(format!("{old}.md")), "旧版本").expect("write old snapshot");

        save_snapshot(&dirs, &document, "新版本", SnapshotRetention::default())
            .expect("save snapshot");
        let remaining = list_snapshots(&dirs, &document);
        assert_eq!(remaining.len(), 1, "{remaining:?}");
        assert!(remaining[0].millis > old);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_snapshot_listing_and_cleanup() {
        let root = std::env::temp_dir().join(format!("rumark-snap-list-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(root.join("config"));
        std::fs::create_dir_all(&root).expect("temp dir");
        let first = root.join("first.md");
        let second = root.join("second.md");
        std::fs::write(&first, "# 一\n").expect("write first");
        std::fs::write(&second, "# 二\n").expect("write second");
        std::fs::write(root.join("no-history.md"), "# 无\n").expect("write third");

        save_snapshot(&dirs, &first, "第一版", SnapshotRetention::default()).expect("快照一");
        save_snapshot(&dirs, &first, "第二版", SnapshotRetention::default()).expect("快照二");
        save_snapshot(&dirs, &second, "另一篇", SnapshotRetention::default()).expect("快照三");

        let documents = workspace_snapshot_documents(&dirs, &root);
        assert_eq!(documents.len(), 2, "{documents:?}");
        let first_entry = documents
            .iter()
            .find(|document| document.path == first)
            .expect("first listed");
        assert_eq!(first_entry.count, 2);

        delete_document_snapshots(&dirs, &first).expect("删除单文档快照");
        assert!(list_snapshots(&dirs, &first).is_empty());
        assert_eq!(workspace_snapshot_documents(&dirs, &root).len(), 1);

        delete_all_snapshots(&dirs).expect("清空全部快照");
        assert!(workspace_snapshot_documents(&dirs, &root).is_empty());
        // 已删除文件遗留的快照同样被清掉。
        assert!(!dirs.snapshots_dir().exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn snapshots_are_deduped_limited_and_listed_newest_first() {
        let root = std::env::temp_dir().join(format!("rumark-snapshots-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(root.join("config"));
        let document = root.join("note.md");
        std::fs::create_dir_all(&root).expect("temp dir");

        assert!(save_snapshot(&dirs, &document, "第一版", SnapshotRetention::default()).is_some());
        // 相同内容不重复记录。
        assert!(save_snapshot(&dirs, &document, "第一版", SnapshotRetention::default()).is_none());
        assert!(save_snapshot(&dirs, &document, "第二版", SnapshotRetention::default()).is_some());
        assert!(save_snapshot(&dirs, &document, "   ", SnapshotRetention::default()).is_none());

        let snapshots = list_snapshots(&dirs, &document);
        assert_eq!(snapshots.len(), 2);
        assert_eq!(snapshots[0].preview, "第二版");
        assert!(snapshots[0].millis > snapshots[1].millis);

        for index in 0..25 {
            save_snapshot(
                &dirs,
                &document,
                &format!("版本 {index}"),
                SnapshotRetention::default(),
            )
            .expect("写入快照");
        }
        assert_eq!(list_snapshots(&dirs, &document).len(), super::MAX_SNAPSHOTS);
        let _ = std::fs::remove_dir_all(root);
    }
}
