//! TUI 终端下的 Vim 模态编辑层。
//!
//! 终端里鼠标操作笨重，故在 `feature = "tui"` 下提供 Normal / Insert / Visual /
//! Command 四种模式与 `:w` / `:q` / `:wq` 等命令行，支持纯键盘完成编辑、保存与退出。
//! 块式 Markdown 编辑器以「块」为行单位，因此 `dd` / `yy` / `p` 对应整块操作，
//! 而 `dw` / `d$` 等字符级操作作用于当前块内文本。

use rgpui::*;

use super::Editor;
use crate::components::{
    Block, BlockRecord, Delete, End, FocusNext, FocusPrev, Home, JumpToBottom, JumpToTop, MoveLeft,
    MoveRight, SelectDown, SelectEnd, SelectHome, SelectLeft, SelectRight, SelectUp, Undo,
    WordMoveLeft, WordMoveRight, WordSelectLeft, WordSelectRight,
};

/// Vim 模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VimMode {
    Normal,
    Insert,
    Visual,
    Command,
}

impl VimMode {
    fn label(self) -> &'static str {
        match self {
            VimMode::Normal => "-- NORMAL --",
            VimMode::Insert => "-- INSERT --",
            VimMode::Visual => "-- VISUAL --",
            VimMode::Command => "",
        }
    }
}

/// TUI Vim 会话状态。
pub(super) struct VimState {
    pub(super) enabled: bool,
    pub(super) mode: VimMode,
    /// 待匹配的计数与操作符，如 `3`、`d`、`g`、`2d`。
    pending: String,
    /// 命令行缓冲区（不含前导 `:`）。
    command: String,
    /// 一过性状态提示（如 `E37: ...`）。
    message: Option<String>,
    /// `yy` / `y` / 可视复制的文本。
    yank: Option<String>,
    /// 命令行模式专用焦点句柄：让焦点离开块编辑上下文，
    /// 避免 Enter 被 `BlockEditor` 的 Newline 绑定先一步消费。
    pub(super) focus: FocusHandle,
}

impl VimState {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            enabled: true,
            mode: VimMode::Normal,
            pending: String::new(),
            command: String::new(),
            message: None,
            yank: None,
            focus: cx.focus_handle(),
        }
    }

    /// 状态栏左侧的模式指示 / 命令行回显。
    pub(super) fn status_label(&self) -> String {
        if !self.enabled {
            return String::new();
        }
        if let Some(message) = &self.message {
            return message.clone();
        }
        if self.mode == VimMode::Command {
            return format!(":{}", self.command);
        }
        if self.pending.is_empty() {
            self.mode.label().to_string()
        } else {
            format!("{} {}", self.mode.label(), self.pending)
        }
    }
}

/// 解析 `:` 命令行（纯函数，便于单测）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum VimCommand {
    Write(Option<String>),
    WriteQuit(Option<String>),
    Quit { force: bool },
    QuitAll { force: bool },
    Edit { path: String, force: bool },
    SetVim(bool),
    Help,
    Unknown(String),
}

pub(super) fn parse_command(line: &str) -> VimCommand {
    let line = line.trim().trim_start_matches(':').trim();
    let (head, args) = match line.split_once(char::is_whitespace) {
        Some((head, args)) => (head, args.trim()),
        None => (line, ""),
    };
    let (name, force) = match head.strip_suffix('!') {
        Some(base) => (base, true),
        None => (head, false),
    };
    let arg = (!args.is_empty()).then(|| args.to_string());
    match name {
        "w" | "write" => VimCommand::Write(arg),
        "wq" | "x" | "xit" | "writequit" => VimCommand::WriteQuit(arg),
        "q" | "quit" => VimCommand::Quit { force },
        "qa" | "qall" => VimCommand::QuitAll { force },
        "e" | "edit" => match arg {
            Some(path) => VimCommand::Edit { path, force },
            None => VimCommand::Unknown(line.to_string()),
        },
        "set" => match args {
            "vim" => VimCommand::SetVim(true),
            "novim" => VimCommand::SetVim(false),
            _ => VimCommand::Unknown(line.to_string()),
        },
        "help" | "h" => VimCommand::Help,
        _ => VimCommand::Unknown(line.to_string()),
    }
}

/// 字符级操作的目标偏移计算范围。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextObject {
    CharForward,
    CharBackward,
    WordForward,
    WordBackward,
    LineStart,
    LineEnd,
}

impl Editor {
    /// 路径弹窗、查找栏等模态浮层打开时，Vim 不拦截按键。
    fn vim_should_passthrough(&self) -> bool {
        self.tui_path_prompt.is_some()
            || self.find_bar.is_some()
            || self.link_dialog.is_some()
            || self.table_insert_dialog.is_some()
            || self.show_unsaved_changes_dialog
            || self.show_new_document_dialog
            || self.show_drop_replace_dialog
            || self.context_menu.is_some()
            || self.titlebar_menu_open.is_some()
            || self.workspace_rename.is_some()
            || self.update_dialog.is_some()
    }

    /// 编辑器根元素的捕获阶段按键钩子；返回 `true` 表示已消费该按键。
    pub(super) fn handle_vim_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(vim) = self.vim.as_ref() else {
            return false;
        };
        if !vim.enabled || self.vim_should_passthrough() {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        // TUI 下 Ctrl+Q 走 Vim 的 `:q` 语义：脏文档只提示命令，不弹需要鼠标的确认框。
        if modifiers.control && !modifiers.platform && !modifiers.alt && event.keystroke.key == "q"
        {
            self.vim_execute_command(":q", window, cx);
            cx.stop_propagation();
            return true;
        }
        // Ctrl/Alt/Platform 组合键（保存、撤销、重做等）交给既有快捷键。
        if modifiers.control || modifiers.platform || modifiers.function || modifiers.alt {
            return false;
        }
        let key = event.keystroke.key.as_str();
        match vim.mode {
            VimMode::Insert => {
                if key == "escape" {
                    self.vim_set_mode(VimMode::Normal, window, cx);
                    cx.stop_propagation();
                    true
                } else {
                    false
                }
            }
            VimMode::Command => {
                self.vim_handle_command_key(key, window, cx);
                cx.stop_propagation();
                true
            }
            VimMode::Normal | VimMode::Visual => {
                self.vim_handle_normal_key(key, window, cx);
                cx.stop_propagation();
                true
            }
        }
    }

    fn vim_set_mode(&mut self, mode: VimMode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vim) = self.vim.as_mut() else {
            return;
        };
        let previous = vim.mode;
        vim.mode = mode;
        vim.pending.clear();
        vim.message = None;
        if mode == VimMode::Command {
            vim.command.clear();
        }
        let focus = vim.focus.clone();
        if mode == VimMode::Command {
            focus.focus(window, cx);
        } else if previous == VimMode::Command {
            if let Some(id) = self.active_entity_id {
                self.focus_block(id);
            } else {
                window.blur();
            }
        }
        cx.notify();
    }

    fn vim_set_message(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(vim) = self.vim.as_mut() {
            vim.message = Some(message);
            cx.notify();
        }
    }

    fn vim_active_block(&self) -> Option<Entity<Block>> {
        self.active_entity_id
            .and_then(|id| self.focusable_entity_by_id(id))
    }

    fn vim_handle_command_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        match key {
            "escape" => {
                self.vim_set_mode(VimMode::Normal, window, cx);
                return;
            }
            "enter" => {
                let command = self
                    .vim
                    .as_mut()
                    .map(|vim| std::mem::take(&mut vim.command))
                    .unwrap_or_default();
                self.vim_set_mode(VimMode::Normal, window, cx);
                self.vim_execute_command(&command, window, cx);
                return;
            }
            "backspace" => {
                if let Some(vim) = self.vim.as_mut() {
                    vim.command.pop();
                    vim.message = None;
                    cx.notify();
                }
                return;
            }
            _ => {}
        }
        let text = single_key_text(key);
        if let Some(text) = text
            && let Some(vim) = self.vim.as_mut()
        {
            vim.command.push_str(&text);
            vim.message = None;
            cx.notify();
        }
    }

    fn vim_handle_normal_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        // 可视模式：选区扩展与 d/y/x 操作优先于普通模式映射。
        if self
            .vim
            .as_ref()
            .is_some_and(|vim| vim.mode == VimMode::Visual)
        {
            self.vim_clear_pending(cx);
            match key {
                "escape" => self.vim_set_mode(VimMode::Normal, window, cx),
                "d" | "x" => self.vim_finish_visual(true, window, cx),
                "y" => self.vim_finish_visual(false, window, cx),
                "h" => self.vim_dispatch(Box::new(SelectLeft), 1, window, cx),
                "l" => self.vim_dispatch(Box::new(SelectRight), 1, window, cx),
                "j" => self.vim_dispatch(Box::new(SelectDown), 1, window, cx),
                "k" => self.vim_dispatch(Box::new(SelectUp), 1, window, cx),
                "w" | "e" => self.vim_dispatch(Box::new(WordSelectRight), 1, window, cx),
                "b" => self.vim_dispatch(Box::new(WordSelectLeft), 1, window, cx),
                "0" | "^" => self.vim_dispatch(Box::new(SelectHome), 1, window, cx),
                "$" => self.vim_dispatch(Box::new(SelectEnd), 1, window, cx),
                ":" => self.vim_set_mode(VimMode::Command, window, cx),
                _ => {}
            }
            return;
        }

        let pending = self
            .vim
            .as_ref()
            .map(|vim| vim.pending.clone())
            .unwrap_or_default();
        let count = pending
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect::<String>()
            .parse::<usize>()
            .unwrap_or(1)
            .clamp(1, 99);
        let operator = pending.chars().find(|ch| !ch.is_ascii_digit());

        // `0` 在无计数前缀时是行首动作，不是计数数字。
        if key == "0" && pending.is_empty() {
            self.vim_dispatch(Box::new(Home), 1, window, cx);
            return;
        }
        // 数字计数：累积到 pending（最长三位）。
        if key.len() == 1 && key.chars().all(|ch| ch.is_ascii_digit()) {
            if pending.len() < 3
                && let Some(vim) = self.vim.as_mut()
            {
                vim.pending.push_str(key);
                cx.notify();
            }
            return;
        }

        // 操作符待定：`d` / `y` 后跟动作或重复自身（`dd` / `yy`）。
        if let Some(op @ ('d' | 'y')) = operator {
            if key == "d" && op == 'd' && pending.chars().filter(|ch| *ch == 'd').count() == 1 {
                self.vim_clear_pending(cx);
                self.vim_delete_block(cx);
                return;
            }
            if key == "y" && op == 'y' && pending.chars().filter(|ch| *ch == 'y').count() == 1 {
                self.vim_clear_pending(cx);
                self.vim_yank_block(cx);
                return;
            }
            if let Some(object) = vim_text_object(key) {
                self.vim_clear_pending(cx);
                self.vim_operate_text(object, op == 'd', window, cx);
                return;
            }
            self.vim_clear_pending(cx);
            return;
        }

        if pending == "g" && key == "g" {
            self.vim_clear_pending(cx);
            self.vim_dispatch(Box::new(JumpToTop), 1, window, cx);
            return;
        }
        if key == "g" {
            self.vim_set_pending("g".to_string(), cx);
            return;
        }
        if key == "d" || key == "y" {
            self.vim_set_pending(format!("{}{}", digits_of(&pending), key), cx);
            return;
        }

        self.vim_clear_pending(cx);
        match key {
            ":" => self.vim_set_mode(VimMode::Command, window, cx),
            "escape" => {
                if let Some(vim) = self.vim.as_mut() {
                    vim.message = None;
                }
                cx.notify();
            }
            "h" => self.vim_dispatch(Box::new(MoveLeft), count, window, cx),
            "l" => self.vim_dispatch(Box::new(MoveRight), count, window, cx),
            "j" => self.vim_dispatch(Box::new(FocusNext), count, window, cx),
            "k" => self.vim_dispatch(Box::new(FocusPrev), count, window, cx),
            "0" | "^" => self.vim_dispatch(Box::new(Home), 1, window, cx),
            "$" => self.vim_dispatch(Box::new(End), 1, window, cx),
            "w" => self.vim_dispatch(Box::new(WordMoveRight), count, window, cx),
            "b" => self.vim_dispatch(Box::new(WordMoveLeft), count, window, cx),
            "e" => self.vim_dispatch(Box::new(WordMoveRight), count, window, cx),
            "G" => self.vim_dispatch(Box::new(JumpToBottom), 1, window, cx),
            "x" => self.vim_dispatch(Box::new(Delete), count, window, cx),
            "u" => self.vim_dispatch(Box::new(Undo), 1, window, cx),
            "i" => self.vim_set_mode(VimMode::Insert, window, cx),
            "a" => {
                self.vim_dispatch(Box::new(MoveRight), 1, window, cx);
                self.vim_set_mode(VimMode::Insert, window, cx);
            }
            "I" => {
                self.vim_dispatch(Box::new(Home), 1, window, cx);
                self.vim_set_mode(VimMode::Insert, window, cx);
            }
            "A" => {
                self.vim_dispatch(Box::new(End), 1, window, cx);
                self.vim_set_mode(VimMode::Insert, window, cx);
            }
            "o" => self.vim_insert_paragraph(true, window, cx),
            "O" => self.vim_insert_paragraph(false, window, cx),
            "v" => {
                self.vim_set_mode(VimMode::Visual, window, cx);
            }
            "V" => {
                self.vim_dispatch(Box::new(SelectHome), 1, window, cx);
                self.vim_dispatch(Box::new(SelectEnd), 1, window, cx);
                self.vim_set_mode(VimMode::Visual, window, cx);
            }
            "p" => self.vim_put(true, cx),
            "P" => self.vim_put(false, cx),
            _ => {}
        }
    }

    fn vim_set_pending(&mut self, pending: String, cx: &mut Context<Self>) {
        if let Some(vim) = self.vim.as_mut() {
            vim.pending = pending;
            cx.notify();
        }
    }

    fn vim_clear_pending(&mut self, cx: &mut Context<Self>) {
        if let Some(vim) = self.vim.as_mut()
            && !vim.pending.is_empty()
        {
            vim.pending.clear();
            cx.notify();
        }
    }

    fn vim_dispatch(
        &mut self,
        action: Box<dyn Action>,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for _ in 0..count {
            window.dispatch_action(action.boxed_clone(), cx);
        }
    }

    fn vim_yank_block(&mut self, cx: &mut Context<Self>) {
        let Some(block) = self.vim_active_block() else {
            return;
        };
        let text = block.read(cx).record.markdown_line(0, None);
        if let Some(vim) = self.vim.as_mut() {
            vim.yank = Some(text);
        }
    }

    /// `dd`：先复制整块文本到 Vim 寄存器，再走统一的块删除流程。
    fn vim_delete_block(&mut self, cx: &mut Context<Self>) {
        let Some(block) = self.vim_active_block() else {
            return;
        };
        let text = block.read(cx).record.markdown_line(0, None);
        if let Some(vim) = self.vim.as_mut() {
            vim.yank = Some(text);
        }
        self.delete_block_via_request(&block, cx);
    }

    /// `p` / `P`：在当前块前/后插入一块寄存器文本。
    fn vim_put(&mut self, after: bool, cx: &mut Context<Self>) {
        let Some(yanked) = self.vim.as_ref().and_then(|vim| vim.yank.clone()) else {
            return;
        };
        let Some(block) = self.vim_active_block() else {
            return;
        };
        let Some(location) = self.document.find_block_location(block.entity_id()) else {
            return;
        };
        let index = if after {
            location.index + 1
        } else {
            location.index
        };
        let inserted = Self::new_block(cx, BlockRecord::paragraph(yanked));
        self.document
            .insert_blocks_at(location.parent, index, vec![inserted.clone()], cx);
        self.focus_block(inserted.entity_id());
        self.mark_dirty(cx);
        cx.notify();
    }

    /// `o` / `O`：在当前块前/后插入空段落并进入插入模式。
    fn vim_insert_paragraph(&mut self, after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.vim_active_block() else {
            return;
        };
        let Some(location) = self.document.find_block_location(block.entity_id()) else {
            return;
        };
        let index = if after {
            location.index + 1
        } else {
            location.index
        };
        let inserted = Self::new_block(cx, BlockRecord::paragraph(String::new()));
        self.document
            .insert_blocks_at(location.parent, index, vec![inserted.clone()], cx);
        self.focus_block(inserted.entity_id());
        self.mark_dirty(cx);
        self.vim_set_mode(VimMode::Insert, window, cx);
    }

    /// 可视模式下按 `d` / `y`：读出当前块选区文本，删除或仅存入寄存器。
    fn vim_finish_visual(&mut self, delete: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(block) = self.vim_active_block() {
            let selected = {
                let block_ref = block.read(cx);
                let range = block_ref.selected_range.clone();
                let text = block_ref.rendered_text();
                (!range.is_empty() && range.start < text.len() && range.end <= text.len())
                    .then(|| text[range].to_string())
            };
            if let Some(text) = selected {
                if let Some(vim) = self.vim.as_mut() {
                    vim.yank = Some(text);
                }
                if delete {
                    block.update(cx, |block, cx| {
                        block.prepare_undo_capture(crate::components::UndoKind::NonCoalescible, cx);
                    });
                    block.update(cx, |block, cx| {
                        block.replace_text_in_range(None, "", window, cx);
                    });
                    self.mark_dirty(cx);
                    self.finalize_pending_undo_capture(cx);
                }
            }
        }
        self.vim_set_mode_normal_keep_dirty(cx);
    }

    fn vim_set_mode_normal_keep_dirty(&mut self, cx: &mut Context<Self>) {
        if let Some(vim) = self.vim.as_mut() {
            vim.mode = VimMode::Normal;
            vim.pending.clear();
            cx.notify();
        }
    }

    /// `dw` / `yw` / `d$` / `y$` 等：对当前块内某段文本执行删除或复制。
    fn vim_operate_text(
        &mut self,
        object: TextObject,
        delete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(block) = self.vim_active_block() else {
            return;
        };
        let (caret, target) = {
            let block_ref = block.read(cx);
            let text = block_ref.rendered_text();
            let caret = block_ref.caret_offset().min(text.len());
            let target = match object {
                TextObject::CharForward => char_forward(text, caret, 1),
                TextObject::CharBackward => char_backward(text, caret, 1),
                TextObject::WordForward => block_ref.next_word_boundary(caret),
                TextObject::WordBackward => block_ref.prev_word_boundary(caret),
                TextObject::LineStart => 0,
                TextObject::LineEnd => text.len(),
            };
            (caret, target)
        };
        let (start, end) = (caret.min(target), caret.max(target));
        if start == end {
            return;
        }
        let yanked = block.read(cx).rendered_text()[start..end].to_string();
        if let Some(vim) = self.vim.as_mut() {
            vim.yank = Some(yanked);
        }
        if delete {
            block.update(cx, |block, cx| {
                block.prepare_undo_capture(crate::components::UndoKind::NonCoalescible, cx);
                block.select_to(target, cx);
            });
            block.update(cx, |block, cx| {
                block.replace_text_in_range(None, "", window, cx);
            });
            self.mark_dirty(cx);
            self.finalize_pending_undo_capture(cx);
        } else {
            block.update(cx, |block, cx| {
                block.move_to(target, cx);
            });
        }
        cx.notify();
    }

    fn vim_execute_command(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        match parse_command(line) {
            VimCommand::Write(path) => {
                if let Some(path) = path {
                    let target = crate::path_prompt::resolve_tui_path(&path);
                    self.save_to_existing_path_async(target, window, cx);
                } else {
                    self.request_save_document(cx);
                }
            }
            VimCommand::WriteQuit(path) => {
                if let Some(path) = path {
                    self.pending_close_after_save = true;
                    let target = crate::path_prompt::resolve_tui_path(&path);
                    self.save_to_existing_path_async(target, window, cx);
                } else if self.document_dirty {
                    self.pending_close_after_save = true;
                    self.request_save_document(cx);
                } else {
                    crate::app_menu::request_quit_application(cx);
                }
            }
            VimCommand::Quit { force } | VimCommand::QuitAll { force } => {
                if force {
                    self.cancel_draft_save();
                    self.clear_draft(cx);
                    self.document_dirty = false;
                    crate::app_menu::quit_application(cx);
                } else if self.document_dirty {
                    self.vim_set_message(
                        "E37: No write since last change (add ! to override)".to_string(),
                        cx,
                    );
                } else {
                    crate::app_menu::request_quit_application(cx);
                }
            }
            VimCommand::Edit { path, force } => {
                if self.document_dirty && !force {
                    self.vim_set_message(
                        "E37: No write since last change (add ! to override)".to_string(),
                        cx,
                    );
                    return;
                }
                let target = crate::path_prompt::resolve_tui_path(&path);
                if !target.is_file() {
                    self.vim_set_message(
                        format!("E212: Can't open file: {}", target.display()),
                        cx,
                    );
                    return;
                }
                self.load_document_from_path_async(target, window.window_handle(), cx);
            }
            VimCommand::SetVim(true) => {
                if let Some(vim) = self.vim.as_mut() {
                    vim.enabled = true;
                    vim.mode = VimMode::Normal;
                    vim.message = None;
                }
                cx.notify();
            }
            VimCommand::SetVim(false) => {
                if let Some(vim) = self.vim.as_mut() {
                    vim.enabled = false;
                    vim.mode = VimMode::Insert;
                    vim.message = None;
                }
                cx.notify();
            }
            VimCommand::Help => {
                self.vim_set_message(
                    ":w :wq :q :q! :e <path> | hjkl wb gg G dd yy p i a o Esc u".to_string(),
                    cx,
                );
            }
            VimCommand::Unknown(command) => {
                self.vim_set_message(format!("E492: Not an editor command: {command}"), cx);
            }
        }
    }
}

fn digits_of(pending: &str) -> String {
    pending
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect()
}

fn vim_text_object(key: &str) -> Option<TextObject> {
    match key {
        "h" => Some(TextObject::CharBackward),
        "l" | "x" | " " => Some(TextObject::CharForward),
        "w" | "e" => Some(TextObject::WordForward),
        "b" => Some(TextObject::WordBackward),
        "0" | "^" => Some(TextObject::LineStart),
        "$" => Some(TextObject::LineEnd),
        _ => None,
    }
}

fn single_key_text(key: &str) -> Option<String> {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if !is_named_key(key) => Some(ch.to_string()),
        _ => None,
    }
}

fn is_named_key(key: &str) -> bool {
    matches!(
        key,
        "tab"
            | "up"
            | "down"
            | "left"
            | "right"
            | "pageup"
            | "pagedown"
            | "insert"
            | "delete"
            | "backspace"
            | "home"
            | "end"
            | "enter"
            | "escape"
    ) || key.starts_with('f') && key.len() > 1 && key[1..].chars().all(|ch| ch.is_ascii_digit())
}

fn char_forward(text: &str, offset: usize, count: usize) -> usize {
    let mut index = offset.min(text.len());
    for _ in 0..count {
        if index >= text.len() {
            break;
        }
        index += 1;
        while index < text.len() && !text.is_char_boundary(index) {
            index += 1;
        }
    }
    index
}

fn char_backward(text: &str, offset: usize, count: usize) -> usize {
    let mut index = offset.min(text.len());
    for _ in 0..count {
        if index == 0 {
            break;
        }
        index -= 1;
        while index > 0 && !text.is_char_boundary(index) {
            index -= 1;
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::{VimMode, VimState, parse_command};
    use rgpui::TestAppContext;

    #[test]
    fn parse_vim_commands() {
        assert_eq!(parse_command(":w"), super::VimCommand::Write(None));
        assert_eq!(
            parse_command("w /tmp/a.md"),
            super::VimCommand::Write(Some("/tmp/a.md".to_string()))
        );
        assert_eq!(parse_command(":wq"), super::VimCommand::WriteQuit(None));
        assert_eq!(parse_command("x"), super::VimCommand::WriteQuit(None));
        assert_eq!(parse_command("q"), super::VimCommand::Quit { force: false });
        assert_eq!(parse_command("q!"), super::VimCommand::Quit { force: true });
        assert_eq!(
            parse_command("qa!"),
            super::VimCommand::QuitAll { force: true }
        );
        assert_eq!(
            parse_command("e! /tmp/a.md"),
            super::VimCommand::Edit {
                path: "/tmp/a.md".to_string(),
                force: true
            }
        );
        assert_eq!(parse_command("set novim"), super::VimCommand::SetVim(false));
        assert_eq!(parse_command("set vim"), super::VimCommand::SetVim(true));
        assert_eq!(
            parse_command("nope"),
            super::VimCommand::Unknown("nope".to_string())
        );
    }

    #[rgpui::test]
    async fn vim_status_label_reflects_mode_and_pending(cx: &mut TestAppContext) {
        let mut state = cx.update(VimState::new);
        assert_eq!(state.status_label(), "-- NORMAL --");
        state.mode = VimMode::Insert;
        assert_eq!(state.status_label(), "-- INSERT --");
        state.mode = VimMode::Normal;
        state.pending = "d".to_string();
        assert_eq!(state.status_label(), "-- NORMAL -- d");
        state.mode = VimMode::Command;
        state.command = "wq".to_string();
        assert_eq!(state.status_label(), ":wq");
    }

    #[test]
    fn char_motions_respect_utf8_boundaries() {
        let text = "你a好";
        assert_eq!(super::char_forward(text, 0, 1), 3);
        assert_eq!(super::char_backward(text, text.len(), 1), 4);
        assert_eq!(super::char_backward(text, 3, 1), 0);
    }
}
