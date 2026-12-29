//! 桌面 / TUI 自定义提示渲染器。
//!
//! `rgpui` 的 `FallbackPromptRenderer` 固定 `w_72()` 且详情单行不折行，
//! 长提示（例如缺中文字体的导出失败说明）会被裁成一截，用户看不到解决办法。
//! 这里注册主题化提示：按窗口宽度自适应卡片、详情按行折行并可滚动、
//! 按钮跟随主题配色，桌面与 TUI 共用同一套提示体验。

use rgpui::util::FluentBuilder as _;
use rgpui::*;

/// 注册桌面 / TUI 自定义提示渲染器；须在主题初始化之后调用。
pub(crate) fn install(cx: &mut App) {
    cx.set_prompt_builder(|level, message, detail, actions, handle, window, cx| {
        let view = cx.new(|cx| DesktopPrompt {
            level,
            message: message.to_string(),
            detail: detail.map(str::to_string),
            actions: actions.to_vec(),
            focus: cx.focus_handle(),
        });
        handle.with_view(view, window, cx)
    });
}

struct DesktopPrompt {
    level: PromptLevel,
    message: String,
    detail: Option<String>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
}

impl EventEmitter<PromptResponse> for DesktopPrompt {}

impl Focusable for DesktopPrompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DesktopPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx).clone();
        let viewport = window.viewport_size();
        let viewport_w = f32::from(viewport.width);
        let viewport_h = f32::from(viewport.height);
        let card_width = (viewport_w - 64.0).clamp(260.0, 560.0);
        let max_card_height = (viewport_h - 64.0).max(200.0);
        let accent = match self.level {
            PromptLevel::Info => theme.button_primary,
            PromptLevel::Warning => theme.warning,
            PromptLevel::Critical => theme.danger,
        };
        // 详情区留足按钮空间，超长内容在卡片内滚动而不是撑破窗口。
        // TUI 按钮按字符格占两行，避免文字基线落到色块外。
        let tui_button = cfg!(feature = "tui");
        let (cell_w, cell_h) = crate::theme::tui_cell_size();
        let button_area = if tui_button {
            cell_h * 2.0 + 12.0
        } else {
            56.0
        };
        let content_max_height = (max_card_height - 8.0 - button_area - 32.0).max(80.0);
        let default_index = self
            .actions
            .iter()
            .position(|action| matches!(action, PromptButton::Ok(_)))
            .or_else(|| self.actions.iter().position(|action| !action.is_cancel()))
            .unwrap_or(0);
        let cancel_index = self
            .actions
            .iter()
            .position(|action| action.is_cancel())
            .unwrap_or_else(|| self.actions.len().saturating_sub(1));

        let mut card = div()
            .cursor_default()
            .track_focus(&self.focus)
            .w(px(card_width))
            .max_w(px(viewport_w.max(240.0) - 32.0))
            .max_h(px(max_card_height))
            .flex()
            .flex_col()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.border)
            .overflow_hidden()
            .child(div().w_full().h(px(4.0)).bg(accent))
            .child(
                div()
                    .w_full()
                    .max_h(px(content_max_height))
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .px(px(20.0))
                    .pt(px(16.0))
                    .pb(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.popover_foreground)
                            .child(self.message.clone()),
                    ),
            );

        if let Some(detail) = self.detail.clone() {
            // 逐行挂载：既保留文案里的显式换行，也允许单行按卡片宽度自然折行，
            // 不再像框架回退弹窗那样被固定宽度裁断。
            let lines = card.children(detail.lines().map(|line| {
                div()
                    .w_full()
                    .text_sm()
                    .line_height(px(20.0))
                    .text_color(theme.muted_foreground)
                    .child(line.to_string())
            }));
            card = lines;
        }

        let card = card.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(8.0))
                .px(px(20.0))
                .pt(px(12.0))
                .pb(px(16.0))
                .children(self.actions.iter().enumerate().map(|(ix, action)| {
                    let primary = matches!(action, PromptButton::Ok(_))
                        || (self.actions.len() == 1 && !action.is_cancel());
                    let (bg, fg, border_color) = if primary {
                        (
                            theme.button_primary,
                            theme.button_primary_foreground,
                            theme.button_primary,
                        )
                    } else if action.is_cancel() {
                        (theme.transparent, theme.muted_foreground, theme.border)
                    } else {
                        (theme.button, theme.button_foreground, theme.border)
                    };
                    let button = div()
                        .flex()
                        .justify_center()
                        .rounded(px(8.0))
                        .bg(bg)
                        .border_1()
                        .border_color(border_color)
                        .cursor_pointer()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .when(tui_button, |this| {
                            // 字符格终端下居中文本默认行高会把基线推到按钮底边甚至
                            // 下一行（「确定」看起来贴在蓝色块外、难以点击）。
                            // 用整格高宽 + 顶部对齐 + 紧凑行高把文字稳定收进色块内。
                            this.w(px((cell_w * 10.0).max(84.0)))
                                .h(px(cell_h * 2.0))
                                .items_start()
                                .pt(px(cell_h * 0.25))
                                .line_height(relative(1.0))
                        })
                        .when(!tui_button, |this| {
                            this.min_w(px(84.0)).h(px(34.0)).items_center()
                        });
                    button
                        .child(action.label().clone())
                        .id(ix)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(PromptResponse(ix));
                            cx.stop_propagation();
                        }))
                })),
        );

        div()
            .size_full()
            .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _window, cx| {
                match event.keystroke.key.as_str() {
                    "enter" => {
                        cx.emit(PromptResponse(default_index));
                        cx.stop_propagation();
                    }
                    "escape" => {
                        cx.emit(PromptResponse(cancel_index));
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                // 遮罩必须 occlude，避免下层视图抢点击与焦点。
                div()
                    .size_full()
                    .absolute()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(theme.overlay.alpha(0.55)),
            )
            .child(
                div()
                    .size_full()
                    .absolute()
                    .top_0()
                    .left_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .child(card),
            )
    }
}
