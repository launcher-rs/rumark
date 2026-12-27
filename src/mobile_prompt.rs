//! Android 弹窗渲染器。
//!
//! `rgpui` 的平台提示在 Android 上走 `FallbackPromptRenderer`：固定 288px 白底、
//! 按钮居中且带细灰边框，与移动端底部弹层的观感脱节，长文案还容易溢出屏幕。
//! 这里注册主题化的自定义提示渲染器：窄屏自适应圆角卡片、顶部级别色条、
//! 左对齐标题与次级说明、至少 46px 的全宽触摸按钮，以及安全区与长内容滚动。

use rgpui::prelude::FluentBuilder as _;
use rgpui::*;

/// 注册 Android 自定义提示渲染器；须在主题初始化之后调用。
pub(crate) fn install(cx: &mut App) {
    cx.set_prompt_builder(|level, message, detail, actions, handle, window, cx| {
        let view = cx.new(|cx| MobilePrompt {
            level,
            message: message.to_string(),
            detail: detail.map(str::to_string),
            actions: actions.to_vec(),
            focus: cx.focus_handle(),
        });
        handle.with_view(view, window, cx)
    });
}

struct MobilePrompt {
    level: PromptLevel,
    message: String,
    detail: Option<String>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
}

impl EventEmitter<PromptResponse> for MobilePrompt {}

impl Focusable for MobilePrompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MobilePrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx).clone();
        let safe = window.safe_area_insets();
        let viewport = window.viewport_size();
        let card_width = crate::editor::mobile::dialog_width(window);
        // 安全区 bottom 在软键盘展开时包含键盘高度，卡片外层按它避让；
        // 卡片内部只补底部手势区（`bottom_safe_area` 已扣掉键盘），避免重复垫高。
        let gesture_bottom = f32::from(crate::editor::mobile::bottom_safe_area(window));
        let max_card_height =
            (f32::from(viewport.height) - 48.0 - f32::from(safe.top) - f32::from(safe.bottom))
                .max(220.0);
        let accent = match self.level {
            PromptLevel::Info => theme.button_primary,
            PromptLevel::Warning => theme.warning,
            PromptLevel::Critical => theme.danger,
        };
        let button_count = self.actions.len().max(1);
        // 给按钮区留出空间，长详情在内容区内部滚动而不是撑破卡片。
        let content_max_height =
            (max_card_height - 40.0 - button_count as f32 * 56.0 - 24.0).max(96.0);

        let card = div()
            .cursor_default()
            .track_focus(&self.focus)
            .w(px(card_width))
            .max_h(px(max_card_height))
            .flex()
            .flex_col()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .rounded(px(20.0))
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
                    .pt(px(18.0))
                    .pb(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.popover_foreground)
                            .child(self.message.clone()),
                    )
                    .when_some(self.detail.clone(), |this, detail| {
                        this.child(
                            div()
                                .w_full()
                                .text_sm()
                                .line_height(px(21.0))
                                .text_color(theme.muted_foreground)
                                .child(detail),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .px(px(20.0))
                    .pt(px(8.0))
                    .pb(px(20.0) + px(gesture_bottom))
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
                        div()
                            .w_full()
                            .h(px(46.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(12.0))
                            .bg(bg)
                            .border_1()
                            .border_color(border_color)
                            .cursor_pointer()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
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
            .child(
                // 与框架回退提示一致：遮罩必须 occlude，避免下层视图抢点击与焦点。
                div()
                    .size_full()
                    .absolute()
                    .top_0()
                    .left_0()
                    .occlude()
                    // 主题 `overlay` 在亮色主题下通常只有 5% 透明度，确保遮罩足够压暗背景。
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
                    .pt(safe.top)
                    .pb(safe.bottom)
                    .child(card),
            )
    }
}
