//! AI 写作助手窗口：输入写作指令，生成结果后可替换 / 追加 / 复制。
//!
//! 打开时捕获当前块选中的文本（无选区则整块）与全文，生成在后台线程调用
//! OpenAI 兼容接口；替换前会校验文档仍是原文，避免异步结果覆盖新编辑。

use std::ops::Range;

use rgpui::input_ui::{Input, InputEvent, InputState};
use rgpui::prelude::FluentBuilder as _;
use rgpui::title_bar::TitleBar;
use rgpui::*;

use super::Editor;
use super::version_history::{DiffLineKind, line_diff};
use crate::i18n::I18nManager;
use crate::theme::{ThemeDimensions, ThemeTypography};

/// 快捷指令（点一下填入指令框，文案来自语言包）。
const PRESETS: [&str; 7] = [
    "ai_preset_polish",
    "ai_preset_expand",
    "ai_preset_condense",
    "ai_preset_summarize",
    "ai_preset_title",
    "ai_preset_translate_en",
    "ai_preset_translate_zh",
];

/// 结果的落点。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ApplyMode {
    Replace,
    Append,
}

/// AI 助手窗口。
pub(crate) struct AiAssistWindow {
    editor: WeakEntity<Editor>,
    /// 待改写的块。
    block_id: EntityId,
    /// 原文在块显示文本中的字节区间。
    range: Range<usize>,
    /// 捕获时的原文（结果应用前用于校验文档未被改动）。
    original: String,
    /// 打开时的全文：可选作为上下文一并发送。
    document_text: String,
    instruction: Entity<InputState>,
    include_context: bool,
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
        document_text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = cx
            .global::<I18nManager>()
            .t("ai_instruction_placeholder", &[]);
        let instruction =
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.as_str()));
        // 指令框里回车直接生成。
        cx.subscribe(&instruction, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.generate(cx);
            }
        })
        .detach();
        Self {
            editor,
            block_id,
            range,
            original,
            document_text,
            instruction,
            include_context: false,
            result: None,
            busy: false,
            error: None,
            focus_handle: cx.focus_handle(),
        }
    }

    /// 后台调用模型生成改写结果。
    fn generate(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let config = crate::ai_assist::AiConfig::from_preferences();
        if !config.is_configured() {
            self.error = Some(cx.global::<I18nManager>().t("ai_not_configured", &[]));
            cx.notify();
            return;
        }
        let instruction = self.instruction.read(cx).value().to_string();
        let text = self.original.clone();
        let context = self.include_context.then(|| self.document_text.clone());
        self.busy = true;
        self.error = None;
        self.result = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::ai_assist::complete(&config, &instruction, &text, context.as_deref())
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
                match result {
                    Ok(reply) => panel.result = Some(reply),
                    Err(err) => {
                        let mut text = err.to_string();
                        if text.contains("404") {
                            text.push(' ');
                            text.push_str(&cx.global::<I18nManager>().t("ai_error_404_hint", &[]));
                        }
                        panel.error = Some(text);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 把结果替换原文或追加到原文之后（替换前校验文档未变化）。
    fn apply_result(&mut self, mode: ApplyMode, window: &mut Window, cx: &mut Context<Self>) {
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
                if mode == ApplyMode::Replace
                    && block.rendered_text().get(range.clone()) != Some(original.as_str())
                {
                    return false;
                }
                let target = match mode {
                    ApplyMode::Replace => range,
                    ApplyMode::Append => range.end..range.end,
                };
                block.replace_text_in_visible_range(target, &result, None, false, cx);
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

    /// 复制结果到剪贴板。
    fn copy_result(&mut self, cx: &mut Context<Self>) {
        if let Some(result) = self.result.clone() {
            cx.write_to_clipboard(ClipboardItem::new_string(result));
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
        let can_apply = result.is_some() && !self.busy;

        // 快捷指令：点一下把文案填进指令框。
        let presets: Vec<AnyElement> = PRESETS
            .iter()
            .map(|key| {
                let label = i18n.t(key, &[]);
                let instruction = self.instruction.clone();
                let value = label.clone();
                div()
                    .id(*key)
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .bg(theme.muted)
                    .text_size(px(11.0))
                    .text_color(theme.foreground)
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.border))
                    .child(SharedString::from(label))
                    .on_click(cx.listener(move |_this, _, window, cx| {
                        instruction
                            .update(cx, |state, cx| state.set_value(value.as_str(), window, cx));
                    }))
                    .into_any_element()
            })
            .collect();

        // 结果与原文的逐行差异，便于判断改动是否合适。
        let diff_rows: Vec<AnyElement> = result
            .as_deref()
            .map(|result| line_diff(&self.original, result))
            .unwrap_or_default()
            .into_iter()
            .map(|line| {
                let (prefix, color, background) = match line.kind {
                    DiffLineKind::Same => (" ", theme.foreground, None),
                    DiffLineKind::Added => ("+", theme.success, Some(theme.success.opacity(0.12))),
                    DiffLineKind::Removed => ("-", theme.danger, Some(theme.danger.opacity(0.12))),
                };
                let mut row = div()
                    .w_full()
                    .px(px(6.0))
                    .text_size(px(12.0))
                    .text_color(color)
                    .child(SharedString::from(format!("{prefix}{}", line.text)));
                if let Some(background) = background {
                    row = row.bg(background);
                }
                row.into_any_element()
            })
            .collect();

        let context_active = self.include_context;
        let content = div()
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
                            .max_h(px(110.0))
                            .overflow_y_scrollbar()
                            .p(px(8.0))
                            .rounded(px(4.0))
                            .bg(theme.muted)
                            .text_size(px(12.0))
                            .child(SharedString::from(source)),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.0))
                    .children(presets),
            )
            .child(Input::new(&self.instruction))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("ai-context-toggle")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(999.0))
                            .text_size(px(11.0))
                            .cursor_pointer()
                            .when(context_active, |this| {
                                this.bg(theme.accent).text_color(theme.accent_foreground)
                            })
                            .when(!context_active, |this| {
                                this.bg(theme.muted).text_color(theme.foreground)
                            })
                            .child(i18n.t("ai_include_context", &[]))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.include_context = !this.include_context;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ai-generate")
                            .label(i18n.t("ai_generate", &[]))
                            .primary()
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.generate(cx))),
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
                    .when(self.busy, |this| {
                        this.child(SharedString::from(i18n.t("ai_generating", &[])))
                    })
                    .children(diff_rows),
            )
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .gap(px(d.dialog_button_gap))
                    .child(
                        Button::new("ai-close")
                            .label(i18n.t("ai_close", &[]))
                            .secondary()
                            .on_click(cx.listener(|_, _, window, _| window.remove_window())),
                    )
                    .child(
                        Button::new("ai-copy")
                            .label(i18n.t("ai_copy", &[]))
                            .secondary()
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_result(cx))),
                    )
                    .child(
                        Button::new("ai-append")
                            .label(i18n.t("ai_append", &[]))
                            .secondary()
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_result(ApplyMode::Append, window, cx)
                            })),
                    )
                    .child(
                        Button::new("ai-replace")
                            .label(i18n.t("ai_replace", &[]))
                            .primary()
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_result(ApplyMode::Replace, window, cx)
                            })),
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
    /// 打开 AI 写作助手：以当前块的选区（无选区时整块）为原文。
    pub(crate) fn open_ai_assist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let enabled = crate::config::read_app_preferences()
            .map(|preferences| preferences.ai_enabled)
            .unwrap_or(false);
        if !enabled {
            // 功能默认关闭：给出开启位置的提示，而不是悄悄无反应。
            let i18n = cx.global::<I18nManager>().snapshot();
            let title = i18n.t("ai_title", &[]);
            let detail = i18n.t("ai_not_enabled", &[]);
            let ok = i18n.t("dialog_ok", &[]);
            let buttons = [ok.as_str()];
            let prompt = window.prompt(PromptLevel::Info, &title, Some(&detail), &buttons, cx);
            cx.spawn(async move |_, _| {
                let _ = prompt.await;
            })
            .detach();
            return;
        }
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
        let document_text = self.serialized_document_text(cx);
        let editor = cx.entity().downgrade();
        let bounds = Bounds::centered(None, size(px(760.0), px(560.0)), cx);
        let handle = cx.open_window(
            crate::app_menu::rumark_window_options(bounds),
            move |window, cx| {
                cx.new(|cx| {
                    AiAssistWindow::new(
                        editor,
                        block_id,
                        range,
                        original,
                        document_text,
                        window,
                        cx,
                    )
                })
            },
        );
        if let Ok(handle) = handle {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
    }
}
