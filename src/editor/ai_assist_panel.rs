//! AI 写作助手窗口：输入写作指令，生成结果后可替换回原文。
//!
//! 打开时捕获当前块选中的文本（无选区则整块），生成在后台线程调用
//! OpenAI 兼容接口；替换前会校验文档仍是原文，避免异步结果覆盖新编辑。

use std::ops::Range;

use rgpui::input_ui::{Input, InputState};
use rgpui::prelude::FluentBuilder as _;
use rgpui::title_bar::TitleBar;
use rgpui::*;

use super::Editor;
use crate::i18n::I18nManager;
use crate::theme::{ThemeDimensions, ThemeTypography};

/// AI 助手窗口。
pub(crate) struct AiAssistWindow {
    editor: WeakEntity<Editor>,
    /// 待改写的块。
    block_id: EntityId,
    /// 原文在块显示文本中的字节区间。
    range: Range<usize>,
    /// 捕获时的原文（结果应用前用于校验文档未被改动）。
    original: String,
    instruction: Entity<InputState>,
    result: Option<String>,
    busy: bool,
    error: Option<String>,
    focus_handle: FocusHandle,
}

impl AiAssistWindow {
    fn new(
        editor: WeakEntity<Editor>,
        block_id: EntityId,
        range: Range<usize>,
        original: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = cx
            .global::<I18nManager>()
            .t("ai_instruction_placeholder", &[]);
        let instruction =
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.as_str()));
        Self {
            editor,
            block_id,
            range,
            original,
            instruction,
            result: None,
            busy: false,
            error: None,
            focus_handle: cx.focus_handle(),
        }
    }

    /// 后台调用模型生成改写结果。
    fn generate(&mut self, cx: &mut Context<Self>) {
        let config = crate::ai_assist::AiConfig::from_preferences();
        if !config.is_configured() {
            self.error = Some(cx.global::<I18nManager>().t("ai_not_configured", &[]));
            cx.notify();
            return;
        }
        let instruction = self.instruction.read(cx).value().to_string();
        let text = self.original.clone();
        self.busy = true;
        self.error = None;
        self.result = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::ai_assist::complete(&config, &instruction, &text) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
                match result {
                    Ok(reply) => panel.result = Some(reply),
                    Err(err) => panel.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 用生成结果替换原文（文档已变化时拒绝覆盖）。
    fn replace_original(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(result) = self.result.clone() else {
            return;
        };
        let range = self.range.clone();
        let original = self.original.clone();
        let applied = self.editor.update(cx, |editor, cx| {
            let Some(block) = editor.focusable_entity_by_id(self.block_id) else {
                return false;
            };
            editor.prepare_undo_capture(crate::components::UndoKind::NonCoalescible, cx);
            block.update(cx, |block, cx| {
                if block.rendered_text().get(range.clone()) != Some(original.as_str()) {
                    return false;
                }
                block.replace_text_in_visible_range(range.clone(), &result, None, false, cx);
                true
            })
        });
        match applied {
            Ok(true) => window.remove_window(),
            _ => {
                self.error = Some(cx.global::<I18nManager>().t("ai_document_changed", &[]));
                cx.notify();
            }
        }
    }
}

impl Render for AiAssistWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx).clone();
        let i18n = cx.global::<I18nManager>().snapshot();
        let t = &ThemeTypography::DEFAULT;
        let d = &ThemeDimensions::DEFAULT;
        let window_title = format!(
            "{} - {}",
            i18n.t("win_app_name", &[]),
            i18n.t("ai_title", &[])
        );
        window.set_window_title(&window_title);

        let source = self.original.clone();
        let result = self.result.clone();
        let can_replace = result.is_some() && !self.busy;
        let content =
            div()
                .w_full()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .key_context("AiAssist")
                .track_focus(&self.focus_handle)
                .bg(theme.background)
                .text_color(theme.foreground)
                .p(px(d.dialog_padding))
                .gap(px(d.dialog_gap))
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.muted_foreground)
                                .child(i18n.t("ai_source_label", &[])),
                        )
                        .child(
                            div()
                                .id("ai-source")
                                .max_h(px(120.0))
                                .overflow_y_scrollbar()
                                .p(px(8.0))
                                .rounded(px(4.0))
                                .bg(theme.muted)
                                .text_size(px(12.0))
                                .child(SharedString::from(source)),
                        ),
                )
                .child(Input::new(&self.instruction))
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .gap(px(8.0))
                        .child(
                            Button::new("ai-generate")
                                .label(i18n.t("ai_generate", &[]))
                                .primary()
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.generate(cx))),
                        )
                        .child(
                            Button::new("ai-replace")
                                .label(i18n.t("ai_replace", &[]))
                                .secondary()
                                .disabled(!can_replace)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.replace_original(window, cx)
                                })),
                        )
                        .child(
                            Button::new("ai-close")
                                .label(i18n.t("ai_close", &[]))
                                .secondary()
                                .on_click(cx.listener(|_, _, window, _| window.remove_window())),
                        ),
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
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .text_color(theme.muted_foreground)
                        .child(i18n.t("ai_result_label", &[])),
                )
                .child(
                    div()
                        .id("ai-result")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_scrollbar()
                        .p(px(8.0))
                        .rounded(px(4.0))
                        .border(px(1.0))
                        .border_color(theme.border)
                        .text_size(px(t.dialog_body_size))
                        .when_some(result, |this, result| {
                            this.child(SharedString::from(result))
                        })
                        .when(self.busy, |this| {
                            this.child(SharedString::from(i18n.t("ai_generating", &[])))
                        }),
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
    /// 打开 AI 写作助手：以当前块的选区（无选区时整块）为原文。
    pub(crate) fn open_ai_assist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.current_edit_target_from_state(cx) else {
            return;
        };
        let block_id = block.entity_id();
        let (range, original) = {
            let block_ref = block.read(cx);
            let text = block_ref.rendered_text();
            let range = if block_ref.selected_range.is_empty() {
                0..text.len()
            } else {
                block_ref.selected_range.clone()
            };
            (
                range.clone(),
                text.get(range.clone()).unwrap_or("").to_string(),
            )
        };
        if original.trim().is_empty() {
            return;
        }
        let editor = cx.entity().downgrade();
        let bounds = Bounds::centered(None, size(px(760.0), px(520.0)), cx);
        let handle = cx.open_window(
            crate::app_menu::rumark_window_options(bounds),
            move |window, cx| {
                cx.new(|cx| AiAssistWindow::new(editor, block_id, range, original, window, cx))
            },
        );
        if let Ok(handle) = handle {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
        let _ = window;
    }
}
