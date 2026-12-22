//! 块的 GPUI [`EntityInputHandler`] 实现。
//!
//! 在 GPUI 基于 UTF-16 的输入法子系统与块内部 UTF-8 表示之间桥接。来自 GPUI 的所有范围参数均为 UTF-16 偏移，需经 `range_from_utf16` 转换后再操作块标题。

use std::ops::Range;

use rgpui::*;

use super::Block;
use super::element;
use crate::components::{BlockEvent, DeleteBack, Newline, UndoKind};

/// Android 软键盘在块首按退格时由 `RgpuiInputConnection` 发来的哨兵字符。
///
/// 光标位于块首（偏移 0）时，原生 `deleteSurroundingText` 算出的删除范围为空，
/// 框架不会回调 [`EntityInputHandler::replace_text_in_range`]，块首降级/合并、
/// 空块删除等块级退格语义会被吞掉。Java 桥改发退格控制字符 `\u{0008}`，这里
/// 转交给 [`Block::on_delete_back`]，与桌面 `DeleteBack` 动作保持一致。
pub(crate) const IME_BLOCK_START_BACKSPACE: &str = "\u{0008}";

impl EntityInputHandler for Block {
    /// 取指定范围的文本。
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.code_language_focus_handle.is_focused(_window) {
            let range = self.code_language_range_from_utf16(&range_utf16);
            actual_range.replace(self.code_language_range_to_utf16(&range));
            return Some(self.code_language_text()[range].to_string());
        }

        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.rendered_text()[range].to_string())
    }

    /// 取当前选区范围。
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if self.code_language_focus_handle.is_focused(_window) {
            return Some(UTF16Selection {
                range: self.code_language_range_to_utf16(&self.code_language_selected_range),
                reversed: self.code_language_selection_reversed,
            });
        }

        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    /// 取输入法标记范围。
    fn marked_text_range(
        &self,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if self.code_language_focus_handle.is_focused(window) {
            return self
                .code_language_marked_range
                .as_ref()
                .map(|range| self.code_language_range_to_utf16(range));
        }

        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    /// 清除输入法标记。
    fn unmark_text(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        if self.code_language_focus_handle.is_focused(window) {
            self.code_language_marked_range = None;
            return;
        }

        self.marked_range = None;
    }

    /// 替换指定范围文本。
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.code_language_focus_handle.is_focused(window) {
            let visible_range = range_utf16
                .as_ref()
                .map(|range| self.code_language_range_from_utf16(range))
                .or(self.code_language_marked_range.clone())
                .unwrap_or(self.code_language_selected_range.clone());
            self.replace_code_language_text_in_range(visible_range, new_text, None, false, cx);
            return;
        }

        // 移动端软键盘回车：Android IME 把回车提交为文本 `"\n"`（不走 Keymap
        // 的 `Newline` 动作），这里转交给块的回车处理，复用拆块、列表出层、
        // 代码块换行等既有语义。`on_newline` 内部的文本替换已置位
        // `newline_dispatch_active`，不会被再次转发。
        if new_text == "\n" && range_utf16.is_none() && !self.newline_dispatch_active {
            self.on_newline(&Newline, window, cx);
            return;
        }

        // 移动端软键盘在块首按退格：IME 算出的删除范围为空，Java 桥改发哨兵字符
        // `\u{0008}`，这里走块级退格处理（标题降级、列表出层、空块删除、并入
        // 上一块）。`on_delete_back` 内部的替换传的是空串，不会再次命中本分支。
        if new_text == IME_BLOCK_START_BACKSPACE && range_utf16.is_none() {
            self.on_delete_back(&DeleteBack, window, cx);
            return;
        }

        if self.cross_block_selected {
            cx.emit(BlockEvent::RequestReplaceCrossBlockSelection {
                text: new_text.to_string(),
                selected_range_relative: None,
                mark_inserted_text: false,
                undo_kind: UndoKind::CoalescibleText,
            });
            return;
        }

        // 成对符号自动补全：只处理非 IME 的单字符输入。
        if range_utf16.is_none()
            && self.marked_range.is_none()
            && let Some(action) = self.auto_pair_action(new_text)
        {
            self.apply_auto_pair(action, new_text, cx);
            return;
        }

        self.prepare_undo_capture(UndoKind::CoalescibleText, cx);
        let visible_range = range_utf16
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        self.replace_text_in_visible_range(visible_range, new_text, None, false, cx);
    }

    /// 替换并标记文本范围。
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.code_language_focus_handle.is_focused(_window) {
            let visible_range = range_utf16
                .as_ref()
                .map(|range| self.code_language_range_from_utf16(range))
                .or(self.code_language_marked_range.clone())
                .unwrap_or(self.code_language_selected_range.clone());
            let selected_range_relative = new_selected_range_utf16.as_ref().map(|range_utf16| {
                // 选区偏移以原始合成文本为准，再按换行展平后的长度换算，
                // 避免先替换换行再换算 UTF-16 造成的位移错乱。
                let raw = crate::text_offsets::utf16_range_to_utf8(new_text, range_utf16);
                let flattened_len = |offset: usize| {
                    new_text[..offset]
                        .replace("\r\n", " ")
                        .replace(['\r', '\n'], " ")
                        .len()
                };
                flattened_len(raw.start)..flattened_len(raw.end)
            });

            self.replace_code_language_text_in_range(
                visible_range,
                new_text,
                selected_range_relative,
                !new_text.is_empty(),
                cx,
            );
            return;
        }

        if self.cross_block_selected {
            let selected_range_relative = new_selected_range_utf16
                .as_ref()
                .map(|range_utf16| Self::utf16_range_to_utf8_in(new_text, range_utf16))
                .map(|relative| relative.start..relative.end);
            cx.emit(BlockEvent::RequestReplaceCrossBlockSelection {
                text: new_text.to_string(),
                selected_range_relative,
                mark_inserted_text: !new_text.is_empty(),
                undo_kind: UndoKind::CoalescibleText,
            });
            return;
        }

        self.prepare_undo_capture(UndoKind::CoalescibleText, cx);
        let visible_range = range_utf16
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let selected_range_relative = new_selected_range_utf16
            .as_ref()
            .map(|range_utf16| Self::utf16_range_to_utf8_in(new_text, range_utf16))
            .map(|relative| relative.start..relative.end);

        self.replace_text_in_visible_range(
            visible_range,
            new_text,
            selected_range_relative,
            !new_text.is_empty(),
            cx,
        );
    }

    /// 取范围对应的绘制边界。
    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.code_language_focus_handle.is_focused(_window) {
            let line = self.code_language_last_layout.as_ref()?;
            let range = self.code_language_range_from_utf16(&range_utf16);
            let start_x = line.x_for_index(range.start);
            let end_x = line.x_for_index(range.end);
            return Some(Bounds::from_corners(
                point(bounds.left() + start_x, bounds.top()),
                point(bounds.left() + end_x, bounds.bottom()),
            ));
        }

        let lines = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let line_height = self.last_line_height;
        let text = self.rendered_text();
        element::range_bounds(lines, bounds, line_height, text, range, self.text_align())
    }

    /// 按坐标取字符索引。
    fn character_index_for_point(
        &mut self,
        pt: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.code_language_focus_handle.is_focused(_window) {
            let index = self.code_language_index_for_mouse_position(pt);
            return Some(Self::utf8_to_utf16_in(self.code_language_text(), index));
        }

        let bounds = self.last_bounds?;
        let lines = self.last_layout.as_ref()?;
        let text = self.rendered_text();
        let ranges = element::hard_line_ranges(text);
        let relative = Point {
            x: pt.x - bounds.left(),
            y: pt.y - bounds.top(),
        };
        let (line_idx, y_in_line) =
            element::wrapped_line_for_y(lines, self.last_line_height, relative.y)?;
        let (Some(layout), Some(range)) = (lines.get(line_idx), ranges.get(line_idx)) else {
            return None;
        };
        let origin_x = element::aligned_line_left(layout, bounds, self.text_align());
        let utf8_offset_in_line = match layout
            .closest_index_for_position(point(pt.x - origin_x, y_in_line), self.last_line_height)
        {
            Ok(idx) | Err(idx) => idx,
        };
        let utf8_index = crate::text_offsets::floor_char_boundary(
            text,
            range.start + utf8_offset_in_line.min(range.len()),
        );
        Some(Self::utf8_to_utf16_in(text, utf8_index))
    }
}

impl Block {
    /// 依据当前选区与右侧字符决定是否自动补全。
    fn auto_pair_action(&self, typed: &str) -> Option<crate::auto_pair::PairAction> {
        let selection = self.selected_range.clone();
        let text = self.render_cache.plain_text();
        let selected = if selection.is_empty() {
            None
        } else {
            Some(text.get(selection.clone())?)
        };
        let next = text
            .get(selection.end..)
            .and_then(|rest| rest.chars().next());
        crate::auto_pair::decide(typed, selected, next)
    }

    /// 执行自动补全：插入成对符号、包住选区或跳过已有闭合符号。
    fn apply_auto_pair(
        &mut self,
        action: crate::auto_pair::PairAction,
        typed: &str,
        cx: &mut Context<Self>,
    ) {
        use crate::auto_pair::PairAction;

        let range = self.selected_range.clone();
        match action {
            PairAction::SkipOver => {
                // 右侧已经是同一个闭合符号：光标越过它，不再插入。
                self.move_to(range.end + typed.len(), cx);
                cx.notify();
            }
            PairAction::InsertPair { close } => {
                self.prepare_undo_capture(UndoKind::CoalescibleText, cx);
                let caret = typed.len();
                let text = format!("{typed}{close}");
                self.replace_text_in_visible_range(range, &text, Some(caret..caret), false, cx);
            }
            PairAction::Wrap { close } => {
                self.prepare_undo_capture(UndoKind::CoalescibleText, cx);
                let selected = self
                    .render_cache
                    .plain_text()
                    .get(range.clone())
                    .unwrap_or("")
                    .to_string();
                let inner = typed.len()..typed.len() + selected.len();
                let text = format!("{typed}{selected}{close}");
                self.replace_text_in_visible_range(range, &text, Some(inner), false, cx);
            }
        }
    }
}
