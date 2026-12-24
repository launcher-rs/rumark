//! 未保存修改对话框与窗口关闭拦截。
//!
//! 文档为脏时，`Editor::on_window_should_close` 返回
//! 假并弹出框架确认框，提供三种选择：保存后关闭、
//! 放弃并关闭、继续编辑。对话框关闭且未关闭窗口时，
//! 焦点恢复到之前活动的块。

use rgpui::*;

use super::Editor;

impl Editor {
    /// 请求关闭当前窗口（先走未保存检查流程）。
    pub(crate) fn request_close_current_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 多标签窗口里关闭动作只关当前标签（最后一标签才关窗），交给宿主处理。
        if self.is_tab_child() {
            #[cfg(not(target_os = "android"))]
            self.defer_request_close_tab(window, cx);
            return;
        }
        // 确认框已开时保持现状（与旧自研守卫同语义；此时挂起状态必为空）。
        if self.show_unsaved_changes_dialog {
            return;
        }
        // 先关掉可能开着的框架对话框（如关于），再走未保存检查流程。
        window.close_dialog(cx);
        self.pending_close_after_save = false;

        if self.on_window_should_close(window, cx) {
            self.close_dialog_restore_focus = None;
            window.remove_window();
        }
    }

    /// 当前是否为多标签窗口中的标签子视图（Android 恒为 false）。
    pub(crate) fn is_tab_child(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        {
            self.tabs_host.is_some()
        }
        #[cfg(target_os = "android")]
        {
            false
        }
    }

    /// 后台任务完成后是否允许直接改窗口编辑标记：非激活标签保存完成不能覆盖当前标签的标记。
    pub(crate) fn is_active_tab_or_standalone(&self, cx: &Context<Self>) -> bool {
        #[cfg(not(target_os = "android"))]
        {
            let Some(host) = self.tabs_host.as_ref().and_then(|host| host.upgrade()) else {
                return true;
            };
            let this_id = cx.entity_id();
            host.read_with(cx, |host, _| host.is_active_editor(this_id))
        }
        #[cfg(target_os = "android")]
        {
            let _ = cx;
            true
        }
    }

    /// 完成「放弃/保存后关闭」：多标签下移除所属标签，独立视图或 Android 下关闭窗口。
    pub(crate) fn close_after_confirmation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(not(target_os = "android"))]
        if self.tabs_host.is_some() {
            cx.emit(super::tabs::EditorTabEvent::CloseTabConfirmed);
            return;
        }
        window.remove_window();
        crate::app_menu::resume_pending_application_quit(cx);
    }

    /// 同步窗口的编辑标记，仅在独立视图或当前激活标签时生效。
    pub(crate) fn sync_window_edited_flag(
        &self,
        window: &mut Window,
        edited: bool,
        cx: &Context<Self>,
    ) {
        if self.is_active_tab_or_standalone(cx) {
            window.set_window_edited(edited);
        }
    }

    /// 关闭对话框后恢复之前记录的焦点块。
    pub(crate) fn restore_focus_after_close_dialog(&mut self, cx: &mut Context<Self>) {
        if let Some(focus_id) = self.close_dialog_restore_focus.take() {
            self.pending_focus = Some(focus_id);
            self.pending_scroll_active_block_into_view = true;
            cx.notify();
        }
    }

    /// 隐藏未保存修改对话框。
    pub(crate) fn hide_unsaved_changes_dialog(&mut self, cx: &mut Context<Self>) {
        if self.show_unsaved_changes_dialog {
            self.show_unsaved_changes_dialog = false;
            cx.notify();
        }
    }

    /// 中止保存后关闭的挂起状态并恢复焦点。
    pub(crate) fn discard_pending_close_after_save(&mut self, cx: &mut Context<Self>) {
        let had_pending_close = self.pending_close_after_save;
        self.pending_close_after_save = false;
        if had_pending_close {
            crate::app_menu::cancel_pending_application_quit(cx);
        }
        self.hide_unsaved_changes_dialog(cx);
        if had_pending_close {
            self.restore_focus_after_close_dialog(cx);
        } else {
            self.close_dialog_restore_focus = None;
        }
    }

    /// 窗口关闭前检查：脏文档弹窗拦截，干净文档直接放行。
    pub(crate) fn on_window_should_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.document_dirty {
            return true;
        }

        // 确认框已开时保持现状，不重复打开。
        if self.show_unsaved_changes_dialog {
            return false;
        }

        // 未保存弹窗打开前，先关掉可能开着的框架对话框（如关于）。
        window.close_dialog(cx);
        self.close_dialog_restore_focus = self.document.focused_block_entity_id(window, cx);
        self.show_unsaved_changes_dialog = true;
        window.blur();
        self.open_unsaved_changes_dialog(window, cx);
        cx.notify();

        false
    }

    /// 点击取消关闭对话框：关闭弹窗并恢复焦点。
    pub(crate) fn on_cancel_close_dialog(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_close_after_save = false;
        self.hide_unsaved_changes_dialog(cx);
        window.close_dialog(cx);
        self.restore_focus_after_close_dialog(cx);
        crate::app_menu::cancel_pending_application_quit(cx);
    }

    /// 点击放弃并关闭：不保存直接移除窗口。
    pub(crate) fn on_discard_and_close(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 用户明确放弃未保存修改：取消草稿任务并清理草稿，避免下次误提示恢复。
        self.cancel_draft_save();
        self.clear_draft(cx);
        self.pending_close_after_save = false;
        self.close_dialog_restore_focus = None;
        self.hide_unsaved_changes_dialog(cx);
        // 窗口可能还会继续存在（只关一个标签），先显式关掉框架对话框层。
        window.close_dialog(cx);
        self.close_after_confirmation(window, cx);
    }

    /// 点击保存并关闭：标记挂起保存等待保存完成后关闭。
    pub(crate) fn on_save_and_close(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_close_after_save = true;
        self.hide_unsaved_changes_dialog(cx);
        window.close_dialog(cx);
        self.pending_save = true;
        cx.notify();
    }
}
