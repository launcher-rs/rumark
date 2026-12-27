//! 移动端触摸输入协调（Android/iOS）。
//!
//! 在绘制阶段挂一个零尺寸桥接元素，注册窗口级 Capture 监听，统一处理两类
//! 触摸语义（桌面端不启用，测试通过开关打开）：
//!
//! 1. **惯性滚动**：触摸拖动的滚动增量交给 `scroll_fling` 采样速度，抬手后启动
//!    惯性；任何新的触摸按下（无论落在哪里）都立即停住惯性。
//! 2. **浏览态不误插光标**：未进入编辑态（没有块聚焦）时，单击正文只浏览——
//!    块的聚焦请求被延后丢弃，不插光标、不弹软键盘；双击（两次轻点）才聚焦
//!    进入编辑态。进入编辑态后单击其它位置即可移动光标、切换块。拖动滚动
//!    不产生聚焦：聚焦请求只记作待定，抬手时若为拖动（`click_count == 0`）丢弃。

use std::time::Duration;

use rgpui::scheduler::Instant;
use rgpui::{
    Bounds, Context, DispatchPhase, Element, ElementId, EntityId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseUpEvent, Pixels,
    Point, ScrollWheelEvent, Style, WeakEntity, Window, px,
};

use super::Editor;

/// 双击判定：两次轻点的最大间隔（从第一次抬手到第二次按下）。
const DOUBLE_TAP_TIMEOUT: Duration = Duration::from_millis(300);
/// 双击判定：两次轻点的最大落点距离。
const DOUBLE_TAP_SLOP: Pixels = px(32.0);

#[cfg(test)]
thread_local! {
    /// 测试用开关：宿主平台默认不启用触摸编辑门控，由测试显式打开。
    static FORCE_TOUCH_EDIT_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 测试用：在当前线程启用触摸编辑门控，Drop 时恢复。
#[cfg(test)]
pub(super) struct TouchEditTestGuard;

#[cfg(test)]
impl Drop for TouchEditTestGuard {
    fn drop(&mut self) {
        FORCE_TOUCH_EDIT_FOR_TEST.with(|flag| flag.set(false));
    }
}

/// 测试用：在当前线程启用触摸编辑门控。
#[cfg(test)]
pub(super) fn enable_touch_edit_for_test() -> TouchEditTestGuard {
    FORCE_TOUCH_EDIT_FOR_TEST.with(|flag| flag.set(true));
    TouchEditTestGuard
}

/// 触摸编辑状态机：轻点/双击判定与延后到抬手应用的块聚焦。
#[derive(Default)]
pub(super) struct TouchEditState {
    /// 本次按下是否允许块聚焦（已在编辑态、或浏览态双击）。
    pub(super) allow_focus: bool,
    /// 本次按下期间块发出的聚焦请求，轻点抬手时才真正应用。
    pub(super) pending_focus: Option<EntityId>,
    /// 本次按下的轻点候选（时间、落点），抬手未拖动时转为 `last_tap`。
    press: Option<(Instant, Point<Pixels>)>,
    /// 最近一次完成的轻点（时间、落点），用于双击判定。
    last_tap: Option<(Instant, Point<Pixels>)>,
}

impl TouchEditState {
    /// 丢弃本次按下的候选与待定聚焦（拖动抬手、点击工具栏等）。
    fn clear_press(&mut self) {
        self.allow_focus = false;
        self.pending_focus = None;
        self.press = None;
    }
}

impl Editor {
    /// 是否启用触摸编辑门控：只在移动端启用，桌面鼠标行为保持不变。
    pub(super) fn touch_edit_enabled() -> bool {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            true
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            #[cfg(test)]
            {
                FORCE_TOUCH_EDIT_FOR_TEST.with(|flag| flag.get())
            }
            #[cfg(not(test))]
            {
                false
            }
        }
    }

    /// 触摸滚动事件是否落在正文视口内（只有正文视口的滚动才计入惯性速度）。
    pub(super) fn touch_scroll_sampling_active(&self, position: Point<Pixels>) -> bool {
        let bounds = self.scroll_handle.bounds();
        bounds.size.height > px(0.0) && bounds.contains(&position)
    }

    /// 触摸按下（窗口级 Capture，先于块自身的鼠标处理）：
    /// 立即停住惯性滚动；并判定本次按下是浏览单击、双击还是编辑态单击。
    pub(super) fn on_touch_pointer_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        if Self::touch_fling_enabled() {
            self.begin_touch_scroll(cx);
        }
        if !Self::touch_edit_enabled() {
            return;
        }
        // 落在滚动条滑块热区：交给滚动条拖拽处理，不参与正文轻点/双击判定，
        // 也不压掉默认行为（滑块自身不抢焦点）。
        if self
            .scrollbar_hit_bounds
            .is_some_and(|bounds| bounds.contains(&event.position))
        {
            self.touch_edit.clear_press();
            self.touch_edit.last_tap = None;
            return;
        }
        let now = cx.background_executor().now();
        // 底部弹层盖在正文之上：弹层内的点按不参与正文轻点/双击判定。
        let in_content =
            self.mobile_sheet.is_none() && self.touch_scroll_sampling_active(event.position);
        if !in_content {
            self.touch_edit.clear_press();
            self.touch_edit.last_tap = None;
            return;
        }
        // 正文触摸的块聚焦统一由本模块在轻点抬手时应用：
        // 压掉 `track_focus` 的「按下即聚焦」默认行为（否则浏览态单击会立刻聚焦、
        // 编辑态拖动起手也会抢走焦点），块内控件的显式聚焦不受影响。
        window.prevent_default();
        self.touch_edit.allow_focus = false;
        self.touch_edit.pending_focus = None;
        // 已在编辑态（有块聚焦）：单击即可聚焦/切换块，光标由块自身按落点移动。
        if self.focused_edit_target(window, cx).is_some() {
            self.touch_edit.allow_focus = true;
            self.touch_edit.press = None;
            self.touch_edit.last_tap = None;
            return;
        }
        // 浏览态：双击（距上次轻点足够近、足够快）才允许进入编辑。
        let double_tap = self.touch_edit.last_tap.is_some_and(|(at, pos)| {
            now.saturating_duration_since(at) <= DOUBLE_TAP_TIMEOUT
                && (event.position - pos).magnitude() <= f64::from(DOUBLE_TAP_SLOP)
        });
        if double_tap {
            self.touch_edit.allow_focus = true;
            self.touch_edit.press = None;
            self.touch_edit.last_tap = None;
        } else {
            self.touch_edit.press = Some((now, event.position));
            self.touch_edit.last_tap = None;
        }
    }

    /// 触摸抬手（窗口级 Capture）：拖动抬手启动惯性；轻点抬手才应用待定的块聚焦。
    pub(super) fn on_touch_pointer_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        if self.scrollbar_drag.is_some() {
            // 触摸拖动滚动条抬手：框架把指针移出内容区，滑块元素的冒泡监听收不到
            // MouseUp，必须在窗口级 Capture 收尾；也不能因此启动惯性滚动。
            self.end_scrollbar_drag(cx);
            self.touch_edit.clear_press();
            self.touch_edit.last_tap = None;
            return;
        }
        if Self::touch_fling_enabled() {
            self.maybe_start_scroll_fling(event.click_count, cx);
        }
        if !Self::touch_edit_enabled() {
            return;
        }
        if event.click_count == 0 {
            // 拖动抬手不是轻点：丢弃候选与待定聚焦，滚动不进入编辑。
            self.touch_edit.clear_press();
            self.touch_edit.last_tap = None;
            return;
        }
        let now = cx.background_executor().now();
        if let Some((_, pos)) = self.touch_edit.press.take() {
            self.touch_edit.last_tap = Some((now, pos));
        }
        if let Some(entity_id) = self.touch_edit.pending_focus.take() {
            self.apply_block_focus_request(entity_id, cx);
        }
        self.touch_edit.allow_focus = false;
    }
}

/// 在绘制阶段注册窗口级触摸监听的零尺寸桥接元素。
///
/// 挂在编辑器根容器的第一个子节点：绘制顺序早于正文，Capture 监听先于
/// 滚动遮罩拿到 `ScrollWheelEvent`（遮罩处理后会 `stop_propagation`），
/// 也先于块自身的 `on_mouse_down` 记录本次按下的编辑语义。
pub(super) struct TouchInputBridge {
    host: WeakEntity<Editor>,
}

impl TouchInputBridge {
    pub(super) fn new(host: WeakEntity<Editor>) -> Self {
        Self { host }
    }
}

impl IntoElement for TouchInputBridge {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TouchInputBridge {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut rgpui::App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (window.request_layout(Style::default(), None, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut rgpui::App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut rgpui::App,
    ) {
        let host = self.host.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let _ = host.update(cx, |editor, cx| {
                editor.on_touch_pointer_down(event, window, cx);
            });
        });
        let host = self.host.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let _ = host.update(cx, |editor, cx| {
                editor.on_touch_pointer_up(event, cx);
            });
        });
        let host = self.host.clone();
        window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !Editor::touch_fling_enabled() {
                return;
            }
            let delta = event.delta.pixel_delta(window.line_height());
            // 正在拖动滚动条：触摸移动按绝对位置驱动滑块，并拦下事件避免正文同时滚动。
            let handled_by_drag = host
                .update(cx, |editor, cx| {
                    if editor.scrollbar_drag.is_some() {
                        editor.update_scrollbar_drag_from_screen_y(f32::from(event.position.y), cx);
                        return true;
                    }
                    if delta.y != px(0.0) && editor.touch_scroll_sampling_active(event.position) {
                        editor.sample_touch_scroll(delta.y, cx);
                    }
                    false
                })
                .unwrap_or(false);
            if handled_by_drag {
                cx.stop_propagation();
            }
        });
    }
}
