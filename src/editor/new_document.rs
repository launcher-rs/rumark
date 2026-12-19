//! 新建空白 Markdown 文档：清空当前窗口内容与未保存确认流程。
//!
//! 桌面端由文件菜单直接开新窗口；Android 单窗口，在当前编辑器内复用
//! [`Editor::replace_document_from_markdown`] 重建文档。已有未保存修改时先弹
//! 三按钮确认框（保存并新建 / 放弃并新建 / 继续编辑），保存完成或放弃后再清空。

use rgpui::*;

use super::Editor;
use crate::i18n::I18nManager;
use crate::theme::{ThemeDimensions, ThemeTypography};

impl Editor {
    /// 请求新建空白 Markdown 文档（脏文档先弹确认框）。
    pub(crate) fn request_new_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.document_loading || self.show_new_document_dialog {
            return;
        }
        if !self.document_dirty {
            self.reset_to_blank_new_document(cx);
            window.set_window_edited(false);
            return;
        }

        // 新建确认框打开前，先关掉可能开着的框架对话框（如关于）。
        window.close_dialog(cx);
        self.dismiss_contextual_overlays(cx);
        self.mobile_sheet = None;
        self.mobile_quick_bar = None;
        self.pending_new_document_after_save = false;
        self.new_document_restore_focus = self
            .document
            .focused_block_entity_id(window, cx)
            .or(self.active_entity_id)
            .or(self.pending_focus);
        self.show_new_document_dialog = true;
        window.blur();
        self.open_new_document_dialog(window, cx);
        cx.notify();
    }

    /// 清空为新建空白文档并聚焦首块（供无脏改动、放弃修改与保存成功后复用）。
    pub(super) fn reset_to_blank_new_document(&mut self, cx: &mut Context<Self>) {
        self.show_new_document_dialog = false;
        self.pending_new_document_after_save = false;
        self.new_document_restore_focus = None;
        self.pending_save = false;
        self.pending_save_as = false;
        self.replace_document_from_markdown(String::new(), None, cx);
        // 显式新建后直接聚焦首块：移动端软键盘随即展开，可开始输入。
        if !self.read_mode
            && let Some(id) = self.first_focusable_entity_id(cx)
        {
            self.focus_block(id);
        }
        cx.notify();
    }

    /// 隐藏新建确认框状态标记。
    fn hide_new_document_dialog(&mut self, cx: &mut Context<Self>) {
        if self.show_new_document_dialog {
            self.show_new_document_dialog = false;
            cx.notify();
        }
    }

    /// 取消新建确认框后恢复先前聚焦的块。
    fn restore_focus_after_new_document_dialog(&mut self, cx: &mut Context<Self>) {
        if let Some(focus_id) = self.new_document_restore_focus.take() {
            self.pending_focus = Some(focus_id);
            self.pending_scroll_active_block_into_view = true;
            cx.notify();
        }
    }

    /// 保存失败或另存取消时中止挂起的「保存后新建」，恢复焦点。
    pub(super) fn abort_pending_new_document_after_save(&mut self, cx: &mut Context<Self>) {
        let had_pending = self.pending_new_document_after_save;
        self.pending_new_document_after_save = false;
        self.show_new_document_dialog = false;
        if had_pending {
            self.restore_focus_after_new_document_dialog(cx);
        } else {
            self.new_document_restore_focus = None;
        }
    }

    /// 点击取消按钮：关闭确认框并恢复原文档焦点。
    pub(crate) fn on_cancel_new_document_dialog(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_new_document_after_save = false;
        self.hide_new_document_dialog(cx);
        window.close_dialog(cx);
        self.restore_focus_after_new_document_dialog(cx);
    }

    /// 点击放弃并新建：丢弃未保存修改并清空为空白文档。
    pub(crate) fn on_discard_and_new_document(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hide_new_document_dialog(cx);
        window.close_dialog(cx);
        self.reset_to_blank_new_document(cx);
        window.set_window_edited(false);
    }

    /// 点击保存并新建：交给延迟保存流程，写盘成功后自动清空为空白文档。
    pub(crate) fn on_save_and_new_document(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_new_document_dialog = false;
        self.pending_new_document_after_save = true;
        window.close_dialog(cx);
        self.pending_save = true;
        cx.notify();
    }

    /// 打开新建文档的未保存确认框（三按钮，约束同未保存关闭确认框）。
    pub(crate) fn open_new_document_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let i18n = cx.global::<I18nManager>().snapshot();
        let title = i18n.t("dialog_new_document_title", &[]);
        let message = i18n.t("dialog_new_document_message", &[]);
        let cancel = i18n.t("dialog_new_document_cancel", &[]);
        let discard = i18n.t("dialog_new_document_discard", &[]);
        let save = i18n.t("dialog_new_document_save", &[]);
        let width = ThemeDimensions::DEFAULT.dialog_width;
        let gap = ThemeDimensions::DEFAULT.dialog_button_gap;
        let editor = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            // 构建闭包是 `Fn`（对话框层每帧重建都会调用），内层闭包捕获先克隆为本轮局部。
            let message = message.clone();
            // 按钮路由用实体直连（见 `dialog_button_click`）。
            let cancel_editor = editor.clone();
            let discard_editor = editor.clone();
            let save_editor = editor.clone();
            dialog
                .width(px(width))
                .title(title.clone())
                .keyboard(false)
                .overlay_closable(false)
                .close_button(false)
                .content(move |content, _, cx| {
                    let theme = cx.theme().clone();
                    let t = &ThemeTypography::DEFAULT;
                    content.child(
                        div()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(t.dialog_button_weight)
                            .line_height(rems(t.text_line_height))
                            .text_color(theme.foreground)
                            .child(message.clone()),
                    )
                })
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(gap))
                        .child(
                            Button::new("cancel-new-document-dialog")
                                .label(cancel.clone())
                                .secondary()
                                .on_click(Self::dialog_button_click(
                                    cancel_editor,
                                    Self::on_cancel_new_document_dialog,
                                )),
                        )
                        .child(
                            Button::new("discard-and-new-document-dialog")
                                .label(discard.clone())
                                .danger()
                                .on_click(Self::dialog_button_click(
                                    discard_editor,
                                    Self::on_discard_and_new_document,
                                )),
                        )
                        .child(
                            Button::new("save-and-new-document-dialog")
                                .label(save.clone())
                                .primary()
                                .on_click(Self::dialog_button_click(
                                    save_editor,
                                    Self::on_save_and_new_document,
                                )),
                        ),
                )
        });
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use rgpui::{ClickEvent, TestAppContext, WindowExt};

    use super::super::Editor;
    use crate::components::InlineTextTree;

    fn init_test_app(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::i18n::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
        });
    }

    fn temp_markdown_path(test_name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rumark-{test_name}-{}-{nanos}.md",
            std::process::id()
        ))
    }

    fn redraw(cx: &mut rgpui::VisualTestContext) {
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
    }

    /// 编辑首块为指定文本并标记脏。
    fn edit_first_block(editor: &mut Editor, text: &str, cx: &mut rgpui::Context<Editor>) {
        let first = editor.document.first_root().expect("root block").clone();
        first.update(cx, |block, _cx| {
            block
                .record
                .set_title(InlineTextTree::plain(text.to_string()));
            block.refresh_render_cache();
        });
        editor.mark_dirty(cx);
    }

    #[rgpui::test]
    async fn new_document_on_clean_document_resets_to_blank(cx: &mut TestAppContext) {
        init_test_app(cx);
        let path = temp_markdown_path("new-doc-clean");
        let (editor, cx) = cx.add_window_view({
            let path = path.clone();
            move |_window, cx| Editor::from_markdown(cx, "old body".to_string(), Some(path))
        });

        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.request_new_document(window, cx);
                assert!(!editor.show_new_document_dialog);
                assert!(!editor.document_dirty);
                assert_eq!(editor.current_document_source(cx), "");
            });
        });

        editor.read_with(cx, |editor, cx| {
            assert!(editor.file_path.is_none(), "新建文档不应保留旧文件路径");
            let roots = editor.document.root_blocks();
            assert_eq!(roots.len(), 1, "应只剩一个空段落");
            assert_eq!(editor.serialized_document_text(cx), "");
        });
        let _ = fs::remove_file(path);
    }

    #[rgpui::test]
    async fn dirty_document_new_requires_confirm_cancel_and_discard(cx: &mut TestAppContext) {
        init_test_app(cx);
        let path = temp_markdown_path("new-doc-dirty");
        let (editor, cx) = cx.add_window_view({
            let path = path.clone();
            move |_window, cx| Editor::from_markdown(cx, "original".to_string(), Some(path))
        });
        editor.update(cx, |editor, cx| edit_first_block(editor, "edited", cx));

        // 第一次请求：脏文档弹确认框，内容不变。
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.request_new_document(window, cx);
                assert!(editor.show_new_document_dialog);
                assert_eq!(editor.current_document_source(cx), "edited");
            });
            assert!(window.has_active_dialog(cx));
        });

        // 取消后保留原文档与脏状态，确认框关闭。
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.on_cancel_new_document_dialog(&ClickEvent::default(), window, cx);
                assert!(!editor.show_new_document_dialog);
                assert!(editor.document_dirty);
                assert_eq!(editor.current_document_source(cx), "edited");
            });
            assert!(!window.has_active_dialog(cx));
        });

        // 再次请求并放弃修改：清空为空白文档并清除旧路径。
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.request_new_document(window, cx);
                assert!(editor.show_new_document_dialog);
                editor.on_discard_and_new_document(&ClickEvent::default(), window, cx);
                assert!(!editor.show_new_document_dialog);
                assert!(!editor.document_dirty);
                assert_eq!(editor.current_document_source(cx), "");
            });
            assert!(!window.has_active_dialog(cx));
        });
        editor.read_with(cx, |editor, _cx| {
            assert!(editor.file_path.is_none());
        });
        let _ = fs::remove_file(path);
    }

    #[rgpui::test]
    async fn save_and_new_document_writes_file_then_clears_content(cx: &mut TestAppContext) {
        init_test_app(cx);
        let path = temp_markdown_path("new-doc-save");
        let cleanup = path.clone();
        cx.on_quit(move || {
            let _ = fs::remove_file(&cleanup);
        });
        let (editor, cx) = cx.add_window_view({
            let path = path.clone();
            move |_window, cx| Editor::from_markdown(cx, "original".to_string(), Some(path))
        });
        editor.update(cx, |editor, cx| edit_first_block(editor, "edited", cx));

        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.request_new_document(window, cx);
                assert!(editor.show_new_document_dialog);
                editor.on_save_and_new_document(&ClickEvent::default(), window, cx);
                assert!(editor.pending_new_document_after_save);
                assert!(!editor.show_new_document_dialog);
            });
            assert!(!window.has_active_dialog(cx));
        });

        redraw(cx);
        cx.run_until_parked();
        redraw(cx);

        assert_eq!(
            fs::read_to_string(&path).expect("read saved markdown"),
            "edited",
            "保存并新建应先落盘原文档 latest 文本"
        );
        editor.read_with(cx, |editor, cx| {
            assert!(!editor.document_dirty);
            assert!(!editor.pending_new_document_after_save);
            assert!(!editor.show_new_document_dialog);
            assert!(editor.file_path.is_none(), "清空后不应再关联旧文件");
            assert_eq!(editor.current_document_source(cx), "");
        });
    }
}
