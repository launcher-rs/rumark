//! 附件管理：列出文档引用的本地图片，支持重命名并同步改写引用。
//!
//! 「文件 → 附件管理」打开独立窗口：左侧是解析出的本地图片（Markdown 图片与
//! HTML `<img>` 都算），底部输入框可改名，改名成功后文档中的引用同步更新并
//! 标记为未保存。远程地址与 `data:` 内嵌图片不在此列。

use std::path::{Path, PathBuf};

use rgpui::input_ui::{Input, InputState};
use rgpui::prelude::FluentBuilder as _;
use rgpui::title_bar::TitleBar;
use rgpui::*;

use super::Editor;
use crate::i18n::{I18nManager, I18nSnapshot};
use crate::theme::{ThemeDimensions, ThemeTypography};

/// 文档中的一处本地图片引用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttachmentEntry {
    /// Markdown / HTML 中书写的原始地址。
    pub(crate) source: String,
    /// 解析后的绝对路径（相对地址按文档目录拼接）。
    pub(crate) path: PathBuf,
    /// 文件是否存在。
    pub(crate) exists: bool,
    /// 文件大小（字节，文件缺失时为 `None`）。
    pub(crate) size: Option<u64>,
}

/// 是否本地图片地址（排除远程、`data:` 与 `blob:`）。
fn is_local_source(source: &str) -> bool {
    let lower = source.trim().to_ascii_lowercase();
    !lower.is_empty()
        && !lower.starts_with("http://")
        && !lower.starts_with("https://")
        && !lower.starts_with("data:")
        && !lower.starts_with("blob:")
}

/// 附件地址转本地路径（与渲染/导出共用 WSL 盘符、`file://` 与百分号解码规则）。
fn resolve_attachment_path(source: &str, base_dir: Option<&Path>) -> PathBuf {
    crate::components::markdown::image::resolve_local_image_path(source, base_dir)
}

/// 收集文档引用的本地图片（按地址去重、按地址排序）。
pub(crate) fn collect_attachments(markdown: &str, base_dir: Option<&Path>) -> Vec<AttachmentEntry> {
    let mut sources: Vec<String> = Vec::new();
    {
        let mut push = |source: &str| {
            let source = source.trim();
            if is_local_source(source) && !sources.iter().any(|item| item == source) {
                sources.push(source.to_string());
            }
        };
        for block in crate::export::parse_blocks(markdown) {
            collect_block_images(&block, &mut push);
        }
    }
    sources.sort();
    sources
        .into_iter()
        .map(|source| {
            let path = resolve_attachment_path(&source, base_dir);
            let metadata = std::fs::metadata(&path).ok();
            AttachmentEntry {
                exists: metadata.is_some(),
                size: metadata.map(|metadata| metadata.len()),
                source,
                path,
            }
        })
        .collect()
}

/// 递归收集块内的图片地址。
fn collect_block_images(block: &crate::export::Block, push: &mut impl FnMut(&str)) {
    use crate::export::Block;
    match block {
        Block::Heading { inline, .. } | Block::Paragraph(inline) => {
            collect_inline_images(inline, push);
        }
        Block::Quote(inner) => {
            for child in inner {
                collect_block_images(child, push);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for child in &item.blocks {
                    collect_block_images(child, push);
                }
            }
        }
        Block::Table { headers, rows, .. } => {
            for cell in headers {
                collect_inline_images(cell, push);
            }
            for row in rows {
                for cell in row {
                    collect_inline_images(cell, push);
                }
            }
        }
        Block::Html(html) => collect_html_images(html, push),
        _ => {}
    }
}

/// 收集行内节点里的图片地址（含强调等嵌套）。
fn collect_inline_images(inline: &[crate::export::Inline], push: &mut impl FnMut(&str)) {
    use crate::export::Inline;
    for node in inline {
        match node {
            Inline::Image { url, .. } => push(url),
            Inline::Strong(inner) | Inline::Emphasis(inner) | Inline::Strike(inner) => {
                collect_inline_images(inner, push);
            }
            // 行内 HTML 在块模型里按文本保存：`<img src="...">` 也要收进附件列表。
            Inline::Text(text) if text.to_ascii_lowercase().contains("<img") => {
                collect_html_images(text, push);
            }
            _ => {}
        }
    }
}

/// 从 HTML 片段里扫 `<img ... src="...">`（单双引号都支持）。
fn collect_html_images(html: &str, push: &mut impl FnMut(&str)) {
    let mut rest = html;
    while let Some(index) = rest.to_ascii_lowercase().find("<img") {
        rest = &rest[index..];
        let lower = rest.to_ascii_lowercase();
        if let Some(src_index) = lower.find("src")
            && let Some(after) = rest[src_index + 3..].trim_start().strip_prefix('=')
        {
            let after = after.trim_start();
            if let Some(quote) = after.chars().next().filter(|ch| *ch == '"' || *ch == '\'')
                && let Some(end) = after[1..].find(quote)
            {
                push(&after[1..1 + end]);
            }
        }
        rest = &rest[4..];
    }
}

/// 改写文档里对某地址的引用（Markdown 链接目标与 HTML `src` 属性）。
pub(crate) fn replace_image_source(markdown: &str, old: &str, new: &str) -> String {
    markdown
        .replace(&format!("]({old})"), &format!("]({new})"))
        .replace(&format!("src=\"{old}\""), &format!("src=\"{new}\""))
        .replace(&format!("src='{old}'"), &format!("src='{new}'"))
}

/// 重命名附件文件，返回引用应改成的新地址（沿用原地址的目录前缀）。
pub(crate) fn rename_attachment(entry: &AttachmentEntry, new_name: &str) -> anyhow::Result<String> {
    let new_name = new_name.trim();
    anyhow::ensure!(
        !new_name.is_empty()
            && !new_name.contains(['/', '\\'])
            && new_name != "."
            && new_name != "..",
        "invalid attachment name"
    );
    let parent = entry.path.parent().unwrap_or_else(|| Path::new(""));
    let target = parent.join(new_name);
    if target == entry.path {
        return Ok(entry.source.clone());
    }
    anyhow::ensure!(
        !target.exists(),
        "target already exists: {}",
        target.display()
    );
    std::fs::rename(&entry.path, &target)?;
    let source_parent = Path::new(&entry.source)
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty());
    Ok(match source_parent {
        Some(dir) => dir.join(new_name).to_string_lossy().replace('\\', "/"),
        None => new_name.to_string(),
    })
}

/// 附件管理窗口：引用列表 + 重命名输入。
pub(crate) struct AttachmentsWindow {
    editor: WeakEntity<Editor>,
    base_dir: Option<PathBuf>,
    entries: Vec<AttachmentEntry>,
    selected: Option<usize>,
    rename_input: Entity<InputState>,
    error: Option<String>,
    focus_handle: FocusHandle,
}

impl AttachmentsWindow {
    fn new(
        editor: WeakEntity<Editor>,
        base_dir: Option<PathBuf>,
        markdown: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let entries = collect_attachments(markdown, base_dir.as_deref());
        let initial_name = entries
            .first()
            .and_then(|entry| entry.path.file_name())
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let rename_input =
            cx.new(|cx| InputState::new(window, cx).default_value(initial_name.as_str()));
        Self {
            editor,
            base_dir,
            selected: (!entries.is_empty()).then_some(0),
            entries,
            rename_input,
            error: None,
            focus_handle: cx.focus_handle(),
        }
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        self.selected = Some(index);
        let name = entry
            .path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let input = self.rename_input.clone();
        input.update(cx, |state, cx| {
            state.set_value(name.as_str(), window, cx);
        });
        self.error = None;
        cx.notify();
    }

    /// 重命名选中附件并把文档引用改写成新地址。
    fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self
            .selected
            .and_then(|index| self.entries.get(index))
            .cloned()
        else {
            return;
        };
        let new_name = self.rename_input.read(cx).value().to_string();
        let new_source = match rename_attachment(&entry, &new_name) {
            Ok(source) => source,
            Err(err) => {
                self.error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let updated = self.editor.update(cx, |editor, cx| {
            let current = editor.serialized_document_text(cx);
            let updated = replace_image_source(&current, &entry.source, &new_source);
            if updated != current {
                editor.replace_document_from_markdown(updated.clone(), None, cx);
                editor.mark_dirty(cx);
            }
            updated
        });
        match updated {
            Ok(markdown) => {
                self.entries = collect_attachments(&markdown, self.base_dir.as_deref());
                self.selected = self
                    .entries
                    .iter()
                    .position(|candidate| candidate.source == new_source)
                    .or_else(|| (!self.entries.is_empty()).then_some(0));
                self.error = None;
                if let Some(index) = self.selected {
                    self.select(index, window, cx);
                    return;
                }
                cx.notify();
            }
            Err(err) => {
                self.error = Some(err.to_string());
                cx.notify();
            }
        }
    }
}

/// 单张附件偏大阈值。
pub(crate) const ATTACHMENT_LARGE_BYTES: u64 = 1024 * 1024;
/// 单张附件过大阈值（粘贴到内容平台极易上传失败）。
pub(crate) const ATTACHMENT_HUGE_BYTES: u64 = 3 * 1024 * 1024;
/// 附件总体积告警阈值。
pub(crate) const ATTACHMENT_TOTAL_WARN_BYTES: u64 = 4 * 1024 * 1024;

/// 附件大小的告警等级：0 正常、1 偏大、2 过大。
pub(crate) fn attachment_size_severity(size: Option<u64>) -> u8 {
    match size {
        Some(bytes) if bytes >= ATTACHMENT_HUGE_BYTES => 2,
        Some(bytes) if bytes >= ATTACHMENT_LARGE_BYTES => 1,
        _ => 0,
    }
}

/// 所有存在附件的字节数合计。
pub(crate) fn total_attachment_size(entries: &[AttachmentEntry]) -> u64 {
    entries.iter().filter_map(|entry| entry.size).sum()
}

/// 附件汇总文案与是否需要告警：`共 N 个附件，合计 X MB`。
pub(crate) fn attachments_summary(
    i18n: &I18nSnapshot,
    entries: &[AttachmentEntry],
) -> (String, bool) {
    let count = entries.len().to_string();
    let total = format_file_size(total_attachment_size(entries));
    let missing = entries.iter().filter(|entry| !entry.exists).count();
    let mut warning = total_attachment_size(entries) >= ATTACHMENT_TOTAL_WARN_BYTES;
    let mut text = if missing > 0 {
        let missing = missing.to_string();
        i18n.t(
            "attachments_total_missing",
            &[("count", &count), ("size", &total), ("missing", &missing)],
        )
    } else {
        i18n.t("attachments_total", &[("count", &count), ("size", &total)])
    };
    if entries
        .iter()
        .any(|entry| attachment_size_severity(entry.size) == 2)
    {
        warning = true;
    }
    if warning {
        text.push('\n');
        text.push_str(&i18n.t("attachments_large_hint", &[]));
    }
    (text, warning)
}

/// 把字节数格式化成易读大小。
pub(super) fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{:.1} MB", value / (KB * KB))
    }
}

impl Render for AttachmentsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx).clone();
        let i18n = cx.global::<I18nManager>().snapshot();
        let t = &ThemeTypography::DEFAULT;
        let d = &ThemeDimensions::DEFAULT;
        let window_title = format!(
            "{} - {}",
            i18n.t("win_app_name", &[]),
            i18n.t("attachments_title", &[])
        );
        window.set_window_title(&window_title);

        let (summary, summary_warning) = if self.entries.is_empty() {
            (String::new(), false)
        } else {
            attachments_summary(&i18n, &self.entries)
        };
        let rows: Vec<AnyElement> = if self.entries.is_empty() {
            vec![
                div()
                    .px(px(8.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("attachments_empty", &[]))
                    .into_any_element(),
            ]
        } else {
            self.entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let selected = self.selected == Some(index);
                    let name = entry
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| entry.source.clone());
                    let status = if entry.exists {
                        entry
                            .size
                            .map(format_file_size)
                            .unwrap_or_else(|| i18n.t("attachments_missing", &[]))
                    } else {
                        i18n.t("attachments_missing", &[])
                    };
                    let severity = attachment_size_severity(entry.size);
                    let row = div()
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|this| this.bg(theme.border))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0));
                    let row = if selected { row.bg(theme.muted) } else { row };
                    let menu_path = entry.path.clone();
                    row.id(("attachment-entry", index))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(SharedString::from(name)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(SharedString::from(entry.source.clone())),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(if !entry.exists || severity >= 2 {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                })
                                .child(SharedString::from(status)),
                        )
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.select(index, window, cx)),
                        )
                        .context_menu(move |menu, _window, cx| {
                            let i18n = cx.global::<I18nManager>().snapshot();
                            let reveal_path = menu_path.clone();
                            let copy_path = menu_path.to_string_lossy().to_string();
                            menu.item(
                                PopupMenuItem::new(i18n.t("attachments_reveal", &[])).on_click(
                                    move |_, _, _cx| {
                                        super::workspace::reveal_in_file_manager(&reveal_path);
                                    },
                                ),
                            )
                            .item(
                                PopupMenuItem::new(i18n.t("attachments_copy_path", &[])).on_click(
                                    move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_path.clone(),
                                        ));
                                    },
                                ),
                            )
                        })
                        .into_any_element()
                })
                .collect()
        };

        let can_rename = self.selected.is_some();
        let content = div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .key_context("Attachments")
            .track_focus(&self.focus_handle)
            .bg(theme.background)
            .text_color(theme.foreground)
            .p(px(d.dialog_padding))
            .gap(px(d.dialog_gap))
            .when(!summary.is_empty(), |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .line_height(relative(1.5))
                        .text_color(if summary_warning {
                            theme.danger
                        } else {
                            theme.foreground
                        })
                        .child(SharedString::from(summary)),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(t.dialog_body_size))
                    .text_color(theme.muted_foreground)
                    .child(i18n.t("attachments_hint", &[])),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(rows),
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
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(Input::new(&self.rename_input)),
                    )
                    .child(
                        Button::new("attachments-rename")
                            .label(i18n.t("attachments_rename", &[]))
                            .primary()
                            .disabled(!can_rename)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.rename_selected(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("attachments-close")
                            .label(i18n.t("attachments_close", &[]))
                            .secondary()
                            .on_click(cx.listener(|_, _, window, _| window.remove_window())),
                    ),
            );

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
    }
}

impl Editor {
    /// 打开附件管理窗口（列出当前文档引用的本地图片并可重命名）。
    pub(crate) fn open_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(not(target_os = "android"))]
        if self.tabs_host.is_some() {
            self.defer_host_select_sidebar_panel(
                super::workspace::WorkspacePanelSection::Attachments,
                window,
                cx,
            );
            return;
        }
        let markdown = self.serialized_document_text(cx);
        let base_dir = self.image_base_dir();
        let editor = cx.entity().downgrade();
        let _ = window;
        // 与版本历史一致：侧栏按钮点击仍在事件分发栈中，Windows 上同步建窗会卡住 UI 线程。
        cx.spawn(async move |_this, cx| {
            cx.update(move |cx| {
                let bounds = Bounds::centered(None, size(px(760.0), px(520.0)), cx);
                let handle = cx.open_window(
                    crate::app_menu::rumark_window_options(bounds),
                    move |window, cx| {
                        cx.new(|cx| AttachmentsWindow::new(editor, base_dir, &markdown, window, cx))
                    },
                );
                if let Ok(handle) = handle {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{collect_attachments, rename_attachment, replace_image_source};

    #[test]
    fn collects_markdown_and_html_images_deduplicated() {
        let markdown = "# 图\n\n![a](pic.png) 与 ![b](./pic.png) 与 ![c](pic.png)\n\n<img src=\"other.jpg\">\n\n![远端](https://x.com/a.png) ![内嵌](data:image/png;base64,AA)\n\n> ![引用](quote.gif)\n\n| 表 |\n| --- |\n| ![单元格](cell.png) |\n";
        let entries = collect_attachments(markdown, None);
        let sources: Vec<&str> = entries.iter().map(|entry| entry.source.as_str()).collect();
        assert_eq!(
            sources,
            vec!["./pic.png", "cell.png", "other.jpg", "pic.png", "quote.gif"]
        );
        assert!(!entries.iter().any(|entry| entry.exists));
    }

    #[test]
    fn resolves_relative_paths_against_base_dir() {
        let root = std::env::temp_dir().join(format!("rumark-attach-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("assets")).expect("temp dir");
        std::fs::write(root.join("assets/pic.png"), b"12345").expect("write image");
        let entries = collect_attachments("![图](assets/pic.png)", Some(&root));
        assert_eq!(entries.len(), 1);
        assert!(entries[0].exists);
        assert_eq!(entries[0].size, Some(5));
        assert_eq!(entries[0].path, root.join("assets/pic.png"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn renames_file_and_rewrites_markdown_and_html_references() {
        let root = std::env::temp_dir().join(format!("rumark-rename-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("assets")).expect("temp dir");
        std::fs::write(root.join("assets/old.png"), b"x").expect("write image");
        let markdown =
            "![a](assets/old.png) 与 <img src=\"assets/old.png\"> 与 [普通链接](assets/old.png)";
        let entries = collect_attachments(markdown, Some(&root));
        assert_eq!(entries.len(), 1);

        let new_source = rename_attachment(&entries[0], "new.png").expect("rename ok");
        assert_eq!(new_source, "assets/new.png");
        assert!(root.join("assets/new.png").exists());
        assert!(!root.join("assets/old.png").exists());

        let updated = replace_image_source(markdown, "assets/old.png", &new_source);
        assert!(updated.contains("![a](assets/new.png)"));
        assert!(updated.contains("src=\"assets/new.png\""));
        // 指向同一文件的普通链接也一并更新，避免留下断链。
        assert!(updated.contains("[普通链接](assets/new.png)"));
        assert!(!updated.contains("assets/old.png"));

        // 目标已存在时拒绝覆盖。
        std::fs::write(root.join("assets/back.png"), b"y").expect("write existing");
        let mut entries = collect_attachments("![b](assets/new.png)", Some(&root));
        let entry = entries.remove(0);
        assert!(rename_attachment(&entry, "back.png").is_err());
        assert!(rename_attachment(&entry, "../escape.png").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn format_size_uses_readable_units() {
        assert_eq!(super::format_file_size(512), "512 B");
        assert_eq!(super::format_file_size(2048), "2.0 KB");
        assert_eq!(super::format_file_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn totals_cover_all_existing_attachments_and_flag_large_files() {
        let entries = vec![
            super::AttachmentEntry {
                source: "a.png".into(),
                path: "a.png".into(),
                exists: true,
                size: Some(2 * 1024 * 1024),
            },
            super::AttachmentEntry {
                source: "b.png".into(),
                path: "b.png".into(),
                exists: true,
                size: Some(5 * 1024 * 1024),
            },
            super::AttachmentEntry {
                source: "missing.png".into(),
                path: "missing.png".into(),
                exists: false,
                size: None,
            },
        ];
        assert_eq!(super::total_attachment_size(&entries), 7 * 1024 * 1024);
        assert_eq!(super::attachment_size_severity(Some(100)), 0);
        assert_eq!(super::attachment_size_severity(Some(2 * 1024 * 1024)), 1);
        assert_eq!(super::attachment_size_severity(Some(5 * 1024 * 1024)), 2);
        assert_eq!(super::attachment_size_severity(None), 0);
    }
}
