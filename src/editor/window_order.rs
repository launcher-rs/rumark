//! 窗口最近激活顺序：多窗口下决定外部打开请求落到哪个窗口。
//!
//! 平台 `active_window()` 只反映「当前」有焦点的窗口，外部双击文件触发单实例
//! 激活时它可能暂时为空；按激活顺序记录仍存活的窗口，就能稳定选到当前激活窗口
//! 或最近激活的窗口，而不是最早创建的窗口。

use rgpui::*;

/// 按最近激活在前排列的窗口句柄列表。
#[derive(Default)]
pub(crate) struct WindowActivationOrder {
    order: Vec<AnyWindowHandle>,
}

impl Global for WindowActivationOrder {}

impl WindowActivationOrder {
    /// 把窗口提到最近激活位置。
    pub(crate) fn note(window: AnyWindowHandle, cx: &mut App) {
        let order = cx.default_global::<WindowActivationOrder>();
        order.order.retain(|existing| *existing != window);
        order.order.insert(0, window);
    }

    /// 当前仍存活的窗口，按最近激活在前返回。
    pub(crate) fn ordered(cx: &App) -> Vec<AnyWindowHandle> {
        let alive = cx.windows();
        if !cx.has_global::<WindowActivationOrder>() {
            return alive;
        }
        let mut result = cx
            .global::<WindowActivationOrder>()
            .order
            .iter()
            .copied()
            .filter(|window| alive.contains(window))
            .collect::<Vec<_>>();
        // 兜底：尚未记录激活的窗口按创建顺序排在后面。
        for window in alive {
            if !result.contains(&window) {
                result.push(window);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::WindowActivationOrder;
    use rgpui::TestAppContext;

    #[rgpui::test]
    async fn notes_most_recent_window_first(cx: &mut TestAppContext) {
        crate::editor::tests::init_editor_test_app(cx);
        cx.update(|cx| {
            crate::app_menu::open_editor_window(cx, String::new(), None);
            let a = cx.active_window().expect("first window should be active");
            crate::app_menu::open_editor_window(cx, String::new(), None);
            let b = cx.active_window().expect("second window should be active");
            assert_ne!(a, b);
            assert_eq!(WindowActivationOrder::ordered(cx).first(), Some(&b));

            WindowActivationOrder::note(a, cx);
            assert_eq!(WindowActivationOrder::ordered(cx).first(), Some(&a));
        });
    }
}
