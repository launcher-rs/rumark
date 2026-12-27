//! 触摸快速滑动的惯性滚动（fling）。
//!
//! rgpui 的触摸拖动只把手指位移逐事件转成 `ScrollWheelEvent`，抬手
//! （`TouchPhase::Ended`）不会继续滚动（核心尚未消费手势动量）。
//! 这里在编辑器侧补齐：窗口级监听触摸滚动增量估算手指速度，抬手后按
//! `ScrollPhysics` 衰减并按渲染帧推进惯性滚动；新触摸按下或外部滚动立即打断。

use std::collections::VecDeque;
use std::time::Duration;

use rgpui::scheduler::Instant;
use rgpui::scroll_physics::ScrollPhysics;
use rgpui::{Context, Pixels, Window, px};

use super::Editor;

/// 相邻采样间隔超过此值视为停顿或切后台，丢弃旧样本重新建立基线。
const SAMPLE_GAP_MAX: Duration = Duration::from_millis(120);
/// 速度估算窗口：取最近这段时间内首尾样本的位移 / 时间。
const VELOCITY_WINDOW: Duration = Duration::from_millis(100);
/// 抬手前最后一次移动超过此时间认为手指已停住，不触发惯性。
const RELEASE_STILLNESS: Duration = Duration::from_millis(80);
/// 触发惯性所需的最小抬手速度（像素/秒）。
const MIN_FLING_VELOCITY: f32 = 150.0;
/// 惯性每 60fps 帧的速度衰减系数（越大滑得越远；0.97 约合 0.998/ms，接近 iOS 手感）。
const FLING_DECELERATION: f32 = 0.97;
/// 采样队列上限（约覆盖 60fps 下 250ms 的样本）。
const MAX_SAMPLES: usize = 24;

/// 惯性物理模型的虚拟边界：物理模型本身不做边界钳制，滚动范围由
/// `tick_fling` 按「不反向移动」原则处理，避免虚拟列表实测高度波动把位置拉回。
const PHYSICS_UNBOUNDED: f32 = 1.0e9;

#[cfg(test)]
thread_local! {
    /// 测试用开关：宿主平台默认不启用触摸惯性，由测试显式打开。
    static FORCE_TOUCH_FLING_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 测试用：在当前线程启用触摸惯性，Drop 时恢复。
#[cfg(test)]
pub(super) struct TouchFlingTestGuard;

#[cfg(test)]
impl Drop for TouchFlingTestGuard {
    fn drop(&mut self) {
        FORCE_TOUCH_FLING_FOR_TEST.with(|flag| flag.set(false));
    }
}

/// 测试用：在当前线程启用触摸惯性。
#[cfg(test)]
pub(super) fn enable_touch_fling_for_test() -> TouchFlingTestGuard {
    FORCE_TOUCH_FLING_FOR_TEST.with(|flag| flag.set(true));
    TouchFlingTestGuard
}

/// 触摸滚动速度采样与惯性状态。
#[derive(Default)]
pub(super) struct ScrollFlingState {
    /// 最近若干次触摸滚动事件的 (时间, 累计滚动位移) 样本，只在位移变化时追加。
    samples: VecDeque<(Instant, Pixels)>,
    /// 本次触摸累计的滚动位移（像素，符号与滚动偏移同向：正=向顶部）。
    travel: Pixels,
    /// 最近一次位移真正变化的时间。
    last_move_at: Option<Instant>,
    /// 惯性是否正在运行。
    active: bool,
    /// 惯性物理模型（位置即纵向偏移，边界 `[-max, 0]`）。
    physics: Option<ScrollPhysics>,
    /// 上次惯性推进时间。
    last_tick_at: Option<Instant>,
}

impl ScrollFlingState {
    /// 惯性是否正在运行。
    pub(super) fn is_active(&self) -> bool {
        self.active
    }

    /// 开始一次触摸：打断惯性并清空旧速度样本。
    pub(super) fn begin_touch(&mut self, now: Instant) {
        self.cancel();
        self.samples.push_back((now, px(0.0)));
    }

    /// 取消惯性并清空速度采样。
    pub(super) fn cancel(&mut self) {
        self.active = false;
        self.physics = None;
        self.last_tick_at = None;
        self.samples.clear();
        self.travel = px(0.0);
        self.last_move_at = None;
    }

    /// 记录一次触摸滚动增量；增量非零时追加样本并返回真。
    pub(super) fn sample_delta(&mut self, delta_y: Pixels, now: Instant) -> bool {
        match self.samples.back() {
            Some(&(last_at, _)) if now.saturating_duration_since(last_at) > SAMPLE_GAP_MAX => {
                // 停顿过久：旧速度作废，以当前累计位移重新建立基线。
                self.samples.clear();
                self.samples.push_back((now, self.travel));
                self.last_move_at = None;
            }
            None => self.samples.push_back((now, self.travel)),
            Some(_) => {}
        }
        self.travel += delta_y;
        if delta_y == px(0.0) {
            return false;
        }
        self.samples.push_back((now, self.travel));
        self.last_move_at = Some(now);
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
        true
    }

    /// 抬手速度（像素/秒，符号与滚动偏移同向：正=向顶部，负=向底部）。
    ///
    /// 手指停住或样本不足时返回 0，不触发惯性。
    pub(super) fn release_velocity(&self, now: Instant) -> f32 {
        let Some(last_move_at) = self.last_move_at else {
            return 0.0;
        };
        if now.saturating_duration_since(last_move_at) > RELEASE_STILLNESS {
            return 0.0;
        }
        let Some(&(end_at, end_y)) = self.samples.back() else {
            return 0.0;
        };
        // 取窗口内最早的样本作为起点，算最近 100ms 的平均速度。
        let mut start = (end_at, end_y);
        for &(at, y) in &self.samples {
            if end_at.saturating_duration_since(at) <= VELOCITY_WINDOW {
                start = (at, y);
                break;
            }
        }
        let dt = end_at.saturating_duration_since(start.0).as_secs_f32();
        if dt <= 0.0 {
            return 0.0;
        }
        (end_y - start.1).as_f32() / dt
    }

    /// 启动惯性：速度或可滚动范围不足返回 false。
    pub(super) fn start_fling(
        &mut self,
        offset_y: Pixels,
        max_offset_y: Pixels,
        velocity_y: f32,
        now: Instant,
    ) -> bool {
        if velocity_y.abs() < MIN_FLING_VELOCITY || max_offset_y <= px(0.0) {
            return false;
        }
        let mut physics = ScrollPhysics::new()
            .with_bounds(-PHYSICS_UNBOUNDED, PHYSICS_UNBOUNDED)
            .with_deceleration(FLING_DECELERATION)
            .overscroll(false);
        physics.set_position(offset_y.as_f32());
        // ScrollPhysics 的速度口径是 60fps 每帧位移。
        physics.fling(velocity_y / 60.0);
        self.active = true;
        self.physics = Some(physics);
        self.last_tick_at = Some(now);
        self.samples.clear();
        self.travel = px(0.0);
        self.last_move_at = None;
        true
    }

    /// 把物理模型的位置对齐到实际滚动偏移：滚动容器夹取或外部修正偏移后，
    /// 下一帧从实际位置继续推进，避免按过期位置反复写回造成跳动。
    pub(super) fn sync_position(&mut self, offset_y: Pixels) {
        if let Some(physics) = self.physics.as_mut()
            && (physics.position() - offset_y.as_f32()).abs() > 0.01
        {
            physics.set_position(offset_y.as_f32());
        }
    }

    /// 推进一帧惯性：返回 `(目标偏移, 是否仍在运动)`；未运行时返回 None。
    ///
    /// 到达边界时只把目标夹到边界并停住，绝不因边界收缩把位置向反方向拉回
    /// （虚拟列表实测行高变化会让可滚动范围短暂缩小，硬夹取会表现为突然回退）。
    pub(super) fn tick_fling(
        &mut self,
        now: Instant,
        max_offset_y: Pixels,
    ) -> Option<(Pixels, bool)> {
        if !self.active {
            return None;
        }
        let last = self.last_tick_at.unwrap_or(now);
        self.last_tick_at = Some(now);
        let dt = now.saturating_duration_since(last).as_secs_f32();
        let max = max_offset_y.max(px(0.0)).as_f32();
        let physics = self.physics.as_mut()?;
        let previous = physics.position();
        let velocity = physics.velocity();
        let moving = physics.tick(dt);
        let raw = physics.position();
        let (target, still_moving) = if velocity < 0.0 && raw <= -max {
            // 向下越过底部：只在本次确实从界内向外越过时停到边界；
            // 若起点已在边界外（范围收缩），保持原位不反向回拉。
            let target = if previous > -max { -max } else { previous };
            physics.set_position(target);
            physics.stop();
            (target, false)
        } else if velocity > 0.0 && raw >= 0.0 {
            let target = if previous < 0.0 { 0.0 } else { previous };
            physics.set_position(target);
            physics.stop();
            (target, false)
        } else {
            (raw, moving)
        };
        Some((px(target), still_moving))
    }

    /// 惯性自然结束：清掉物理模型，等待下一次触摸重新采样。
    pub(super) fn finish_fling(&mut self) {
        self.cancel();
    }
}

impl Editor {
    /// 是否启用触摸惯性：只在移动端启用，桌面鼠标滚动保持原行为。
    pub(super) fn touch_fling_enabled() -> bool {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            true
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            #[cfg(test)]
            {
                FORCE_TOUCH_FLING_FOR_TEST.with(|flag| flag.get())
            }
            #[cfg(not(test))]
            {
                false
            }
        }
    }

    /// 触摸按下：打断惯性并重置速度采样基线。
    pub(super) fn begin_touch_scroll(&mut self, cx: &mut Context<Self>) {
        if !Self::touch_fling_enabled() {
            return;
        }
        let now = cx.background_executor().now();
        self.scroll_fling.begin_touch(now);
    }

    /// 触摸拖动产生滚动增量：记录速度样本。
    pub(super) fn sample_touch_scroll(&mut self, delta_y: Pixels, cx: &mut Context<Self>) {
        if !Self::touch_fling_enabled() {
            return;
        }
        let now = cx.background_executor().now();
        self.scroll_fling.sample_delta(delta_y, now);
    }

    /// 程序化滚动/滚条拖拽前打断惯性并清空速度采样。
    pub(super) fn cancel_scroll_fling(&mut self) {
        self.scroll_fling.cancel();
    }

    /// 触摸抬起：按采样速度启动惯性滚动。
    pub(super) fn maybe_start_scroll_fling(&mut self, click_count: usize, cx: &mut Context<Self>) {
        // 触摸拖动结束时框架把 click_count 置 0；普通点击为 1。
        if !Self::touch_fling_enabled()
            || click_count != 0
            || cx.reduce_motion()
            || self.scroll_fling.is_active()
            || self.scrollbar_drag.is_some()
        {
            return;
        }
        let now = cx.background_executor().now();
        let velocity_y = self.scroll_fling.release_velocity(now);
        let offset_y = self.scroll_handle.offset().y;
        let max_offset_y = self.scroll_handle.max_offset().y.max(px(0.0));
        if !self
            .scroll_fling
            .start_fling(offset_y, max_offset_y, velocity_y, now)
        {
            return;
        }
        // notify 触发下一帧渲染，随后由 `step_scroll_fling_frame` 按帧推进。
        self.reveal_scrollbar(cx);
    }

    /// 渲染帧推进惯性滚动：按帧间隔衰减速度并写回滚动偏移，请求下一帧直到停下。
    pub(super) fn step_scroll_fling_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.scroll_fling.is_active() {
            return;
        }
        let now = cx.background_executor().now();
        let actual_offset = self.scroll_handle.offset();
        self.scroll_fling.sync_position(actual_offset.y);
        let max_offset_y = self.scroll_handle.max_offset().y.max(px(0.0));
        let Some((target, moving)) = self.scroll_fling.tick_fling(now, max_offset_y) else {
            self.scroll_fling.finish_fling();
            return;
        };
        let mut offset = actual_offset;
        if offset.y != target {
            offset.y = target;
            // 在本帧 render 内直接写共享偏移，随后按新偏移挂载行，避免闪屏。
            self.scroll_handle.set_offset(offset);
            // 惯性滚动期间同样取消下一帧把活动块重新居中的排队滚动。
            self.pending_scroll_active_block_into_view = false;
            self.pending_scroll_recheck_after_layout = false;
        }
        // 滚动条保持可见：临近淡出时重新点亮。
        if std::time::Instant::now() + Duration::from_millis(300) >= self.scrollbar_visible_until {
            self.reveal_scrollbar(cx);
        }
        if moving {
            // 下一帧再推进（对齐屏幕刷新节奏，120Hz 设备同样顺滑）。
            window.request_animation_frame();
        } else {
            self.scroll_fling.finish_fling();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在 16ms 帧间隔下喂入一串触摸滚动增量，返回稳定后的抬手速度。
    fn feed_velocity(deltas: &[f32], start: Instant) -> f32 {
        let mut state = ScrollFlingState::default();
        state.begin_touch(start);
        let mut now = start;
        for &delta in deltas {
            now += Duration::from_millis(16);
            state.sample_delta(px(delta), now);
        }
        state.release_velocity(now)
    }

    #[test]
    fn release_velocity_tracks_recent_movement() {
        let start = Instant::now();
        // 每帧向上滚 20px（偏移减小）→ 约 -1250 px/s。
        let deltas = [-20.0; 5];
        let velocity = feed_velocity(&deltas, start);
        assert!(
            velocity < -1000.0 && velocity > -1500.0,
            "快速向上滑动应得到约 -1250 px/s 的速度，实际 {velocity}"
        );
    }

    #[test]
    fn release_velocity_is_zero_when_finger_pauses_before_release() {
        let start = Instant::now();
        let mut state = ScrollFlingState::default();
        state.begin_touch(start);
        let mut now = start;
        for _ in 0..4 {
            now += Duration::from_millis(16);
            state.sample_delta(px(-20.0), now);
        }
        // 停住超过释放静止阈值再抬手。
        now += Duration::from_millis(120);
        assert_eq!(
            state.release_velocity(now),
            0.0,
            "手指停住后抬手不应触发惯性"
        );
        // 停住后再动：旧速度作废，只按新基线重新累积。
        state.sample_delta(px(-20.0), now);
        now += Duration::from_millis(16);
        state.sample_delta(px(-20.0), now);
        let velocity = state.release_velocity(now);
        assert!(
            velocity < -500.0 && velocity > -3000.0,
            "重新移动后应按新基线估算速度，实际 {velocity}"
        );
    }

    #[test]
    fn fling_starts_only_above_minimum_velocity_and_range() {
        let now = Instant::now();
        let mut state = ScrollFlingState::default();
        assert!(!state.start_fling(px(0.0), px(500.0), MIN_FLING_VELOCITY - 1.0, now));
        assert!(!state.start_fling(px(0.0), px(0.0), -2000.0, now));
        assert!(state.start_fling(px(0.0), px(500.0), -2000.0, now));
        assert!(state.is_active());
    }

    #[test]
    fn fling_moves_and_decays_to_stop_within_bounds() {
        let now = Instant::now();
        let mut state = ScrollFlingState::default();
        assert!(
            state.start_fling(px(0.0), px(1000.0), -3000.0, now),
            "应启动惯性"
        );
        let mut t = now;
        let mut last = px(0.0);
        let mut frames = 0;
        loop {
            t += Duration::from_millis(16);
            let Some((target, moving)) = state.tick_fling(t, px(1000.0)) else {
                break;
            };
            assert!(target <= last, "向上甩动应持续减小偏移");
            last = target;
            frames += 1;
            if !moving {
                break;
            }
            assert!(frames < 300, "惯性应最终停止");
        }
        assert!(last < px(-200.0), "惯性应滑出可观距离，实际只到 {last:?}");
        assert!(last >= px(-1000.0), "惯性不应越过底部边界");
    }

    #[test]
    fn fling_stops_at_edge() {
        let now = Instant::now();
        let mut state = ScrollFlingState::default();
        assert!(
            state.start_fling(px(-90.0), px(100.0), -5000.0, now),
            "应启动惯性"
        );
        let mut t = now;
        let mut last = px(-90.0);
        for _ in 0..100 {
            t += Duration::from_millis(16);
            let Some((target, moving)) = state.tick_fling(t, px(100.0)) else {
                break;
            };
            last = target;
            if !moving {
                break;
            }
        }
        assert_eq!(last, px(-100.0), "应停在可滚动底部边界");
    }

    #[test]
    fn shrinking_scroll_range_never_moves_fling_backward() {
        let now = Instant::now();
        let mut state = ScrollFlingState::default();
        assert!(state.start_fling(px(-80.0), px(500.0), -3000.0, now));
        // 模拟虚拟列表实测高度变化让可滚动范围短暂收缩到 60px。
        let (target, moving) = state
            .tick_fling(now + Duration::from_millis(16), px(60.0))
            .expect("惯性应仍在运行");
        assert!(
            target <= px(-80.0),
            "范围收缩不应把偏移向反方向拉回，实际 {target:?}"
        );
        assert!(!moving, "越过新边界后应停住而不是来回弹");
    }

    #[test]
    fn sync_position_resumes_from_actual_scroll_offset() {
        let now = Instant::now();
        let mut state = ScrollFlingState::default();
        assert!(state.start_fling(px(-100.0), px(500.0), -3000.0, now));
        state.sync_position(px(-160.0));
        let (target, moving) = state
            .tick_fling(now + Duration::from_millis(16), px(500.0))
            .expect("惯性应仍在运行");
        assert!(moving);
        assert!(
            target < px(-160.0),
            "同步后应从实际偏移继续向前推进，实际 {target:?}"
        );
        assert!(target > px(-260.0), "单帧推进距离应合理，实际 {target:?}");
    }
}
