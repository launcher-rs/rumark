//! 桌面端标签页跨窗口拖放与拖拽动画。
//!
//! 框架把 `active_drag` 存在 `App` 级，并且 Windows 在鼠标按下后 `SetCapture`，
//! 因此拖出源窗口后，鼠标移动与释放仍会派发给源窗口（坐标为源窗口客户区坐标，
//! 可以超出窗口边界）。据此把 `window.bounds().origin + event.position` 还原成
//! 屏幕坐标，再与其它窗口的 `bounds()` 求交：
//!
//! - 落在源窗口内：实时调整标签顺序，带位移动画；
//! - 落在源窗口外：显示「拆出」预览，释放时拆成新窗口；
//! - 落在另一个 Rumark 窗口内：高亮目标窗口，释放时把该标签合并进目标窗口。

use std::path::PathBuf;
use std::time::Duration;

use rgpui::*;

use super::EditorTabs;

/// 拖拽载荷：让框架的 `on_drop` / `drag_over` 只响应标签拖拽。
#[derive(Clone)]
pub(crate) struct TabDragPayload {
    pub(crate) source: AnyWindowHandle,
    pub(crate) index: usize,
    pub(crate) label: String,
    /// 被拖标签对应的文档路径，用于预测目标窗口是否会走「激活已打开标签」。
    pub(crate) path: Option<PathBuf>,
}

/// 当前拖拽的落点语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabDragMode {
    /// 仍在源窗口内：调整顺序。
    Source,
    /// 已拖出源窗口：释放时拆分为新窗口。
    Detach,
    /// 落在目标窗口内：释放时把该标签合并进去。
    Merge(AnyWindowHandle),
}

/// 跟随鼠标的浮动标签预览。
pub(crate) struct TabDragPreview {
    pub(crate) label: String,
    pub(crate) hint: String,
    pub(crate) mode: TabDragMode,
}

impl Render for TabDragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = rgpui::Theme::global(cx).clone();
        let accent = match self.mode {
            TabDragMode::Source => theme.border,
            TabDragMode::Detach | TabDragMode::Merge(_) => theme.accent,
        };
        div()
            .w(px(220.0))
            .max_w(px(220.0))
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(theme.background)
            .border(px(1.5))
            .border_color(accent)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(theme.foreground)
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(if matches!(self.mode, TabDragMode::Source) {
                        theme.muted_foreground
                    } else {
                        accent
                    })
                    .child(self.hint.clone()),
            )
            .with_animation(
                "tab-drag-preview-enter",
                Animation::new(Duration::from_millis(160)).with_easing(ease_out_cubic),
                |this, delta| this.opacity(delta).top(px(-6.0 * (1.0 - delta))),
            )
    }
}

/// 应用级拖拽会话；同时供源窗口与目标窗口在渲染时读取落点反馈。
pub(crate) struct TabDragGlobal {
    pub(crate) payload: TabDragPayload,
    pub(crate) mode: TabDragMode,
    pub(crate) preview: Option<Entity<TabDragPreview>>,
    /// `drag_over` 在绘制阶段记录当前悬停的标签下标，供下一次鼠标移动做实时重排。
    pub(crate) hovered_tab: Option<usize>,
    /// 源窗口可拆分标签数（至少两个才允许拆出）。
    pub(crate) source_tab_count: usize,
    /// 每次重排递增，驱动标签滑入动画。
    pub(crate) seq: u64,
    /// 目标窗口已打开同一文件时，提示「激活已打开窗口」而非「合并」。
    pub(crate) merge_activates_existing: bool,
}

impl Global for TabDragGlobal {}

/// 各窗口客户区在屏幕坐标中的边界缓存。
///
/// 事件分发期间框架禁止 `update` 已在调用栈上的窗口，因此不能临时遍历窗口取 `bounds()`；
/// 每个 `EditorTabs` 在渲染时登记自己的 bounds，拖拽落点判定只读这份缓存。
#[derive(Default)]
pub(crate) struct TabWindowBounds {
    entries: Vec<(AnyWindowHandle, Bounds<Pixels>)>,
}

impl Global for TabWindowBounds {}

impl TabWindowBounds {
    fn bounds_for(&self, window: AnyWindowHandle) -> Option<Bounds<Pixels>> {
        self.entries
            .iter()
            .find(|(handle, _)| *handle == window)
            .map(|(_, bounds)| *bounds)
    }
}

/// 渲染时登记窗口屏幕边界。
pub(crate) fn note_window_bounds(window: AnyWindowHandle, bounds: Bounds<Pixels>, cx: &mut App) {
    let alive = cx.windows();
    let cache = cx.default_global::<TabWindowBounds>();
    if let Some(entry) = cache
        .entries
        .iter_mut()
        .find(|(handle, _)| *handle == window)
    {
        entry.1 = bounds;
    } else {
        cache.entries.push((window, bounds));
    }
    cache.entries.retain(|(handle, _)| alive.contains(handle));
}

fn drag_hint(
    mode: TabDragMode,
    source_tab_count: usize,
    activates_existing: bool,
    cx: &App,
) -> String {
    let i18n = cx.global::<crate::i18n::I18nManager>().snapshot();
    match mode {
        TabDragMode::Source => i18n.t("tab_drag_reorder", &[]).to_string(),
        TabDragMode::Detach if source_tab_count < 2 => {
            i18n.t("tab_drag_need_multiple", &[]).to_string()
        }
        TabDragMode::Detach => i18n.t("tab_drag_detach", &[]).to_string(),
        TabDragMode::Merge(_) if activates_existing => {
            i18n.t("tab_drag_activate_existing", &[]).to_string()
        }
        TabDragMode::Merge(_) => i18n.t("tab_drag_merge", &[]).to_string(),
    }
}

fn with_global_mut<R>(cx: &mut App, f: impl FnOnce(&mut TabDragGlobal) -> R) -> Option<R> {
    if !cx.has_global::<TabDragGlobal>() {
        return None;
    }
    Some(f(cx.global_mut::<TabDragGlobal>()))
}

/// 开始拖拽：创建浮动预览并登记会话。
pub(crate) fn begin_tab_drag(
    payload: TabDragPayload,
    source_tab_count: usize,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TabDragPreview> {
    let hint = if source_tab_count < 2 {
        drag_hint(TabDragMode::Detach, source_tab_count, false, cx)
    } else {
        drag_hint(TabDragMode::Source, source_tab_count, false, cx)
    };
    let preview = cx.new(|_cx| TabDragPreview {
        label: payload.label.clone(),
        hint,
        mode: TabDragMode::Source,
    });
    if cx.has_global::<TabDragGlobal>() {
        cx.remove_global::<TabDragGlobal>();
    }
    cx.set_global(TabDragGlobal {
        payload,
        mode: TabDragMode::Source,
        preview: Some(preview.clone()),
        hovered_tab: None,
        source_tab_count,
        seq: 0,
        merge_activates_existing: false,
    });
    window.refresh();
    preview
}

/// 结束拖拽并清理会话。
pub(crate) fn end_tab_drag(cx: &mut App) {
    if cx.has_global::<TabDragGlobal>() {
        cx.remove_global::<TabDragGlobal>();
    }
}

/// 会话是否由该窗口发起。
pub(crate) fn is_dragging_from(window: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<TabDragGlobal>()
        .is_some_and(|drag| drag.payload.source == window)
}

/// 在绘制阶段注册窗口级鼠标监听器的零尺寸桥接元素。
///
/// `Window::on_mouse_event` 要求处于 paint 阶段；而 `Render::render` 只是构建元素树，
/// 因此挂一个零尺寸元素，在它的 `paint` 中注册不依赖 hitbox 的 Capture 监听器，
/// 这样鼠标拖出窗口外时仍能收到移动与释放事件。
pub(crate) struct TabDragMouseBridge {
    host: WeakEntity<EditorTabs>,
}

impl TabDragMouseBridge {
    pub(crate) fn new(host: WeakEntity<EditorTabs>) -> Self {
        Self { host }
    }
}

impl IntoElement for TabDragMouseBridge {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TabDragMouseBridge {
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
        cx: &mut App,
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
        _cx: &mut App,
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
        _cx: &mut App,
    ) {
        let host = self.host.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                handle_drag_mouse_move(event, window, cx, host.clone());
            }
        });
        let host = self.host.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                handle_drag_mouse_up(event, window, cx, host.clone());
            }
        });
    }
}

/// 当前悬浮在源窗口标签栏上的标签下标（由 `drag_over` 在绘制阶段写入）。
pub(crate) fn note_hovered_tab(index: usize, cx: &mut App) {
    with_global_mut(cx, |drag| drag.hovered_tab = Some(index));
}

/// 按屏幕坐标解析落点：按窗口 z-order 从上到下找命中的窗口。
pub(crate) fn resolve_drop_target(
    source: AnyWindowHandle,
    pointer_screen: Point<Pixels>,
    source_tab_count: usize,
    cx: &App,
) -> TabDragMode {
    let order = cx.window_stack().unwrap_or_else(|| cx.windows());
    let cache = cx.try_global::<TabWindowBounds>();
    for handle in order {
        let Some(bounds) = cache.and_then(|cache| cache.bounds_for(handle)) else {
            continue;
        };
        if !bounds.contains(&pointer_screen) {
            continue;
        }
        if handle == source {
            return TabDragMode::Source;
        }
        if handle.downcast::<EditorTabs>().is_some() {
            return TabDragMode::Merge(handle);
        }
        // 落在其它应用窗口上，仍视为「拖出源窗口」。
        break;
    }
    if source_tab_count >= 2 {
        TabDragMode::Detach
    } else {
        TabDragMode::Source
    }
}

/// 更新落点模式与预览文案；返回新旧模式是否不同。
fn set_mode(mode: TabDragMode, cx: &mut App) -> bool {
    let Some((old, source_tab_count, dragged_path)) = cx
        .try_global::<TabDragGlobal>()
        .map(|drag| (drag.mode, drag.source_tab_count, drag.payload.path.clone()))
    else {
        return false;
    };
    if old == mode {
        return false;
    }
    #[cfg(not(target_family = "wasm"))]
    let activates_existing = match mode {
        TabDragMode::Merge(target) => dragged_path
            .as_deref()
            .and_then(|path| {
                target
                    .downcast::<EditorTabs>()?
                    .read_with(cx, |tabs, _| {
                        tabs.all_editor_entities().iter().any(|editor| {
                            editor.read_with(cx, |candidate, _| {
                                candidate.document_path() == Some(path)
                            })
                        })
                    })
                    .ok()
            })
            .unwrap_or(false),
        _ => false,
    };
    #[cfg(target_family = "wasm")]
    let activates_existing = {
        let _ = dragged_path;
        false
    };
    let hint = drag_hint(mode, source_tab_count, activates_existing, cx);
    let preview = with_global_mut(cx, |drag| {
        drag.mode = mode;
        drag.merge_activates_existing = activates_existing;
        drag.preview.clone()
    })
    .flatten();
    if let Some(preview) = preview {
        preview.update(cx, |preview, cx| {
            preview.mode = mode;
            preview.hint = hint;
            cx.notify();
        });
    }
    true
}

/// 源窗口拖拽中的鼠标移动：更新落点、实时重排并刷新目标窗口反馈。
pub(crate) fn handle_drag_mouse_move(
    event: &MouseMoveEvent,
    window: &mut Window,
    cx: &mut App,
    host: WeakEntity<EditorTabs>,
) {
    if !is_dragging_from(window.window_handle(), cx) {
        return;
    }
    if !cx.has_active_drag() {
        end_tab_drag(cx);
        window.refresh();
        return;
    }
    let source = window.window_handle();
    let origin = window.bounds().origin;
    let pointer_screen = point(origin.x + event.position.x, origin.y + event.position.y);
    let (source_tab_count, current_index, old_mode) = {
        let Some(drag) = cx.try_global::<TabDragGlobal>() else {
            return;
        };
        (drag.source_tab_count, drag.payload.index, drag.mode)
    };
    let mode = resolve_drop_target(source, pointer_screen, source_tab_count, cx);
    if mode != old_mode {
        let previous_target = old_mode;
        set_mode(mode, cx);
        refresh_drop_feedback(source, previous_target, mode, cx);
    }
    if mode == TabDragMode::Source {
        let hovered = cx
            .try_global::<TabDragGlobal>()
            .and_then(|drag| drag.hovered_tab)
            .unwrap_or(current_index);
        if hovered != current_index {
            let moved = host
                .update(cx, |tabs, cx| {
                    if hovered < tabs.tab_count_desktop() {
                        tabs.move_tab(current_index, hovered, cx);
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if moved {
                with_global_mut(cx, |drag| {
                    drag.payload.index = hovered;
                    drag.hovered_tab = None;
                    drag.seq += 1;
                });
            }
        }
    }
}

/// 源窗口拖拽释放：执行拆分或跨窗口合并；源窗口内的顺序调整已在移动时完成。
pub(crate) fn handle_drag_mouse_up(
    event: &MouseUpEvent,
    window: &mut Window,
    cx: &mut App,
    host: WeakEntity<EditorTabs>,
) {
    let Some(drag) = cx.try_global::<TabDragGlobal>() else {
        return;
    };
    if drag.payload.source != window.window_handle() {
        return;
    }
    let index = drag.payload.index;
    let mode = drag.mode;
    let source = drag.payload.source;
    let previous_target = mode;
    end_tab_drag(cx);
    refresh_drop_feedback(source, previous_target, TabDragMode::Source, cx);
    window.refresh();
    match mode {
        TabDragMode::Source => {
            // 同窗口重排在 MouseMove 阶段已完成，这里无需再动。
        }
        TabDragMode::Detach => {
            cx.stop_propagation();
            let Some(handle) = window.window_handle().downcast::<EditorTabs>() else {
                return;
            };
            let origin = window.bounds().origin;
            let pointer_screen = point(origin.x + event.position.x, origin.y + event.position.y);
            // 让拆出的新窗口标签栏靠近鼠标释放点，而不是跳到屏幕正中。
            let preferred_origin = point(pointer_screen.x - px(120.0), pointer_screen.y - px(16.0));
            cx.defer(move |cx| {
                let _ = handle.update(cx, |tabs, window, cx| {
                    tabs.detach_tab_to_new_window_at(index, Some(preferred_origin), window, cx);
                });
            });
        }
        TabDragMode::Merge(target) => {
            cx.stop_propagation();
            let Some(target) = target.downcast::<EditorTabs>() else {
                return;
            };
            let _ = host.update(cx, |tabs, cx| tabs.move_tab_to_window(index, target, cx));
        }
    }
}

/// 落点变化时刷新源/目标窗口的高亮。
fn refresh_drop_feedback(
    source: AnyWindowHandle,
    old: TabDragMode,
    new: TabDragMode,
    cx: &mut App,
) {
    let mut windows = vec![];
    if let TabDragMode::Merge(handle) = old {
        windows.push(handle);
    }
    if let TabDragMode::Merge(handle) = new {
        windows.push(handle);
    }
    if matches!(old, TabDragMode::Detach) || matches!(new, TabDragMode::Detach) {
        windows.push(source);
    }
    for handle in windows {
        // 源窗口正处于事件分发栈上，不能再次 update；它自身会随拖拽帧自动刷新。
        if handle == source {
            continue;
        }
        let _ = handle.update(cx, |_, window, _| window.refresh());
    }
}

/// 渲染落点提示条（目标窗口合并 / 源窗口拆出），只在拖拽期间出现。
pub(crate) fn render_drop_badge(window: AnyWindowHandle, cx: &App) -> Option<AnyElement> {
    let drag = cx.try_global::<TabDragGlobal>()?;
    let hint = match drag.mode {
        TabDragMode::Detach if drag.source_tab_count >= 2 => Some(drag_hint(
            drag.mode,
            drag.source_tab_count,
            drag.merge_activates_existing,
            cx,
        )),
        TabDragMode::Merge(target) if target == window => Some(drag_hint(
            drag.mode,
            drag.source_tab_count,
            drag.merge_activates_existing,
            cx,
        )),
        _ => None,
    }?;
    let theme = rgpui::Theme::global(cx).clone();
    Some(
        div()
            .id("tab-drag-drop-badge")
            .absolute()
            .top(px(6.0))
            .right(px(16.0))
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(5.0))
            .bg(theme.accent)
            .text_color(theme.background)
            .text_size(px(12.0))
            .child(hint)
            .with_animation(
                "tab-drag-badge-enter",
                Animation::new(Duration::from_millis(120)).with_easing(ease_out_cubic),
                |this, delta| this.opacity(delta),
            )
            .into_any_element(),
    )
}

/// 目标窗口是否正处于「可合并」高亮状态。
pub(crate) fn is_merge_target(window: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<TabDragGlobal>()
        .is_some_and(|drag| matches!(drag.mode, TabDragMode::Merge(target) if target == window))
}

/// 源窗口是否正处于「可拆出」状态。
pub(crate) fn is_detach_source(window: AnyWindowHandle, cx: &App) -> bool {
    cx.try_global::<TabDragGlobal>()
        .is_some_and(|drag| drag.mode == TabDragMode::Detach && drag.payload.source == window)
}
