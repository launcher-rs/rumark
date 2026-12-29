//! 文件/文件夹选择与另存路径提示。
//!
//! 桌面平台走系统原生对话框（`cx.prompt_for_paths` / `cx.prompt_for_new_path`）；
//! TUI 终端没有原生对话框，改为在活动编辑器内挂一层路径输入浮层，确认后把结果
//! 通过同一条 oneshot 通道交回调用方，因此上层打开/保存/导出流程无需区分平台。

use futures::channel::oneshot;
use rgpui::*;

/// 打开文件/文件夹选择提示（TUI 下由应用内路径输入浮层承担）。
pub(crate) fn prompt_for_paths(
    cx: &mut App,
    options: PathPromptOptions,
) -> oneshot::Receiver<Result<Option<Vec<PickedPath>>>> {
    #[cfg(all(feature = "tui", not(target_os = "android")))]
    {
        let (tx, rx) = oneshot::channel();
        spawn_tui_prompt(cx, move |editor, window, cx| {
            editor.open_tui_paths_prompt(window, cx, options, tx);
        });
        rx
    }
    #[cfg(not(all(feature = "tui", not(target_os = "android"))))]
    {
        cx.prompt_for_paths(options)
    }
}

/// 编辑器方法内（已持有窗口与上下文）直接发起的路径提示。
#[cfg(all(feature = "tui", not(target_os = "android")))]
pub(crate) fn editor_prompt_for_paths(
    editor: &mut crate::editor::Editor,
    window: &mut Window,
    cx: &mut Context<crate::editor::Editor>,
    options: PathPromptOptions,
) -> oneshot::Receiver<Result<Option<Vec<PickedPath>>>> {
    let (tx, rx) = oneshot::channel();
    editor.open_tui_paths_prompt(window, cx, options, tx);
    rx
}

/// 编辑器方法内（已持有窗口与上下文）直接发起的另存路径提示。
#[cfg(all(feature = "tui", not(target_os = "android")))]
pub(crate) fn editor_prompt_for_new_path(
    editor: &mut crate::editor::Editor,
    window: &mut Window,
    cx: &mut Context<crate::editor::Editor>,
    directory: &std::path::Path,
    suggested_name: Option<&str>,
) -> oneshot::Receiver<Result<Option<SavePath>>> {
    let (tx, rx) = oneshot::channel();
    editor.open_tui_save_prompt(window, cx, directory, suggested_name, tx);
    rx
}

#[cfg(not(all(feature = "tui", not(target_os = "android"))))]
pub(crate) fn editor_prompt_for_paths(
    _editor: &mut crate::editor::Editor,
    _window: &mut Window,
    cx: &mut Context<crate::editor::Editor>,
    options: PathPromptOptions,
) -> oneshot::Receiver<Result<Option<Vec<PickedPath>>>> {
    cx.prompt_for_paths(options)
}

#[cfg(not(all(feature = "tui", not(target_os = "android"))))]
pub(crate) fn editor_prompt_for_new_path(
    _editor: &mut crate::editor::Editor,
    _window: &mut Window,
    cx: &mut Context<crate::editor::Editor>,
    directory: &std::path::Path,
    suggested_name: Option<&str>,
) -> oneshot::Receiver<Result<Option<SavePath>>> {
    cx.prompt_for_new_path(directory, suggested_name)
}

#[cfg(all(feature = "tui", not(target_os = "android")))]
mod tui_impl {
    use std::path::{Path, PathBuf};

    use futures::channel::oneshot;
    use rgpui::prelude::FluentBuilder as _;
    use rgpui::*;

    use crate::editor::Editor;
    use crate::i18n::I18nManager;

    /// 路径提示的结果通道类型。
    pub(crate) enum TuiPathPromptResult {
        Paths(oneshot::Sender<Result<Option<Vec<PickedPath>>>>),
        Save(oneshot::Sender<Result<Option<SavePath>>>),
    }

    /// 路径提示的用途。
    pub(crate) enum TuiPathPromptKind {
        Open { files: bool, directories: bool },
        Save { suggested_name: Option<String> },
    }

    /// 挂在编辑器上的 TUI 路径输入浮层状态。
    pub(crate) struct TuiPathPrompt {
        kind: TuiPathPromptKind,
        custom_title: Option<String>,
        pub(crate) value: String,
        pub(crate) cursor: usize,
        error: Option<String>,
        result: Option<TuiPathPromptResult>,
        restore_focus: Option<FocusHandle>,
        focus: FocusHandle,
    }

    impl Editor {
        /// 打开文件/文件夹路径输入浮层。
        pub(crate) fn open_tui_paths_prompt(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
            options: PathPromptOptions,
            sender: oneshot::Sender<Result<Option<Vec<PickedPath>>>>,
        ) {
            self.cancel_tui_path_prompt(window, cx);
            let kind = TuiPathPromptKind::Open {
                files: options.files,
                directories: options.directories,
            };
            let initial = if options.directories {
                std::env::current_dir()
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            self.install_tui_path_prompt(
                window,
                cx,
                kind,
                options.prompt.map(|prompt| prompt.to_string()),
                initial,
                TuiPathPromptResult::Paths(sender),
            );
        }

        /// 打开另存/导出路径输入浮层。
        pub(crate) fn open_tui_save_prompt(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
            directory: &Path,
            suggested_name: Option<&str>,
            sender: oneshot::Sender<Result<Option<SavePath>>>,
        ) {
            self.cancel_tui_path_prompt(window, cx);
            let initial = directory
                .join(suggested_name.unwrap_or("untitled.md"))
                .display()
                .to_string();
            self.install_tui_path_prompt(
                window,
                cx,
                TuiPathPromptKind::Save {
                    suggested_name: suggested_name.map(str::to_owned),
                },
                None,
                initial,
                TuiPathPromptResult::Save(sender),
            );
        }

        fn install_tui_path_prompt(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
            kind: TuiPathPromptKind,
            custom_title: Option<String>,
            initial: String,
            result: TuiPathPromptResult,
        ) {
            let restore_focus = window.focused(cx);
            // 先移除块焦点，避免按键继续落到文档输入处理器。
            window.blur();
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let cursor = initial.len();
            self.tui_path_prompt = Some(TuiPathPrompt {
                kind,
                custom_title,
                value: initial,
                cursor,
                error: None,
                result: Some(result),
                restore_focus,
                focus,
            });
            cx.notify();
        }

        /// 处理路径浮层内的按键（可打印字符、光标移动、删除、确认与取消）。
        pub(crate) fn handle_tui_path_key(
            &mut self,
            keystroke: &Keystroke,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            if self.tui_path_prompt.is_none() {
                return;
            }
            match keystroke.key.as_str() {
                "escape" => {
                    self.cancel_tui_path_prompt(window, cx);
                    return;
                }
                "enter" => {
                    self.confirm_tui_path_prompt(window, cx);
                    return;
                }
                _ => {}
            }
            let control = keystroke.modifiers.control;
            let alt = keystroke.modifiers.alt;
            let mut changed = false;
            if let Some(prompt) = self.tui_path_prompt.as_mut() {
                let key = keystroke.key.as_str();
                match key {
                    // 终端内纯键盘编辑路径：Emacs 风格行编辑键，避免鼠标或反复按方向键。
                    "a" if control => {
                        prompt.cursor = 0;
                        changed = true;
                    }
                    "e" if control => {
                        prompt.cursor = prompt.value.len();
                        changed = true;
                    }
                    "u" if control => {
                        prompt.value.drain(..prompt.cursor);
                        prompt.cursor = 0;
                        prompt.error = None;
                        changed = true;
                    }
                    "k" if control => {
                        prompt.value.truncate(prompt.cursor);
                        prompt.error = None;
                        changed = true;
                    }
                    "backspace" if alt => {
                        let mut prev = prompt.cursor;
                        while let Some(index) = prev_char_boundary(&prompt.value, prev) {
                            let ch = prompt.value[index..prev].chars().next();
                            if ch.is_some_and(|ch| ch == '/' || ch.is_whitespace()) {
                                break;
                            }
                            prev = index;
                        }
                        if prev < prompt.cursor {
                            prompt.value.replace_range(prev..prompt.cursor, "");
                            prompt.cursor = prev;
                            prompt.error = None;
                            changed = true;
                        }
                    }
                    "backspace" if !control && !alt => {
                        if let Some(prev) = prev_char_boundary(&prompt.value, prompt.cursor) {
                            prompt.value.replace_range(prev..prompt.cursor, "");
                            prompt.cursor = prev;
                            prompt.error = None;
                            changed = true;
                        }
                    }
                    "delete" if !control && !alt => {
                        if let Some(next) = next_char_boundary(&prompt.value, prompt.cursor) {
                            prompt.value.replace_range(prompt.cursor..next, "");
                            prompt.error = None;
                            changed = true;
                        }
                    }
                    "left" if !control && !alt => {
                        if let Some(prev) = prev_char_boundary(&prompt.value, prompt.cursor) {
                            prompt.cursor = prev;
                            changed = true;
                        }
                    }
                    "right" if !control && !alt => {
                        if let Some(next) = next_char_boundary(&prompt.value, prompt.cursor) {
                            prompt.cursor = next;
                            changed = true;
                        }
                    }
                    "home" => {
                        prompt.cursor = 0;
                        changed = true;
                    }
                    "end" => {
                        prompt.cursor = prompt.value.len();
                        changed = true;
                    }
                    _ if !control && !alt => {
                        let text = keystroke
                            .key_char
                            .as_deref()
                            .filter(|text| !text.is_empty())
                            .map(str::to_owned)
                            .or_else(|| {
                                let mut chars = key.chars();
                                match (chars.next(), chars.next()) {
                                    (Some(_), None) if !is_named_key(key) => Some(key.to_string()),
                                    _ => None,
                                }
                            });
                        if let Some(text) = text {
                            prompt.value.insert_str(prompt.cursor, &text);
                            prompt.cursor += text.len();
                            prompt.error = None;
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
            if changed {
                cx.notify();
            }
        }

        pub(crate) fn confirm_tui_path_prompt(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let Some(mut prompt) = self.tui_path_prompt.take() else {
                return;
            };
            let raw = prompt.value.trim().to_string();
            if raw.is_empty() {
                let message = cx
                    .global::<I18nManager>()
                    .snapshot()
                    .t("tui_path_prompt_empty", &[]);
                prompt.error = Some(message);
                self.tui_path_prompt = Some(prompt);
                cx.notify();
                return;
            }
            let path = resolve_tui_path(&raw);
            let outcome: std::result::Result<(), String> = match &prompt.kind {
                TuiPathPromptKind::Open { files, directories } => {
                    let display = path.display().to_string();
                    if !path.exists() {
                        Err(cx
                            .global::<I18nManager>()
                            .snapshot()
                            .t("tui_path_prompt_not_found", &[("path", display.as_str())]))
                    } else if path.is_dir() && !*directories {
                        Err(cx
                            .global::<I18nManager>()
                            .snapshot()
                            .t("tui_path_prompt_not_file", &[("path", display.as_str())]))
                    } else if !path.is_dir() && !*files {
                        Err(cx
                            .global::<I18nManager>()
                            .snapshot()
                            .t("tui_path_prompt_not_dir", &[("path", display.as_str())]))
                    } else {
                        if let Some(TuiPathPromptResult::Paths(sender)) = prompt.result.take() {
                            let _ = sender.send(Ok(Some(vec![PickedPath::local(path)])));
                        }
                        Ok(())
                    }
                }
                TuiPathPromptKind::Save { suggested_name } => {
                    let mut target = path;
                    if target.is_dir() {
                        let name = suggested_name
                            .clone()
                            .unwrap_or_else(|| "untitled.md".to_string());
                        target = target.join(name);
                    }
                    if let Some(TuiPathPromptResult::Save(sender)) = prompt.result.take() {
                        let _ = sender.send(Ok(Some(SavePath::local(target))));
                    }
                    Ok(())
                }
            };
            match outcome {
                Ok(()) => {
                    restore_prompt_focus(prompt.restore_focus, window, cx);
                    cx.notify();
                }
                Err(message) => {
                    prompt.error = Some(message);
                    self.tui_path_prompt = Some(prompt);
                    cx.notify();
                }
            }
        }

        pub(crate) fn cancel_tui_path_prompt(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let Some(mut prompt) = self.tui_path_prompt.take() else {
                return;
            };
            if let Some(result) = prompt.result.take() {
                match result {
                    TuiPathPromptResult::Paths(sender) => {
                        let _ = sender.send(Ok(None));
                    }
                    TuiPathPromptResult::Save(sender) => {
                        let _ = sender.send(Ok(None));
                    }
                }
            }
            restore_prompt_focus(prompt.restore_focus, window, cx);
            cx.notify();
        }

        /// 渲染 TUI 路径输入浮层（全屏遮罩 + 字符格对齐面板）。
        pub(crate) fn render_tui_path_prompt_overlay(
            &self,
            theme: &Theme,
            window: &Window,
            cx: &mut Context<Self>,
        ) -> Option<AnyElement> {
            let prompt = self.tui_path_prompt.as_ref()?;
            let i18n = cx.global::<I18nManager>().snapshot();
            let (cell_w, cell_h) = crate::theme::tui_cell_size();
            let viewport = window.viewport_size();
            let cols = (f32::from(viewport.width) / cell_w).floor().max(1.0) as usize;
            let rows = (f32::from(viewport.height) / cell_h).floor().max(1.0) as usize;
            let panel_cols = cols.saturating_sub(4).clamp(1, 64);
            // 输入区占两行字符格（首行文字 + 次行内边距），按钮占两行，总高 8 格。
            let panel_rows = 8usize.min(rows.max(1));
            let left = (cols.saturating_sub(panel_cols) / 2) as f32 * cell_w;
            let top = (rows.saturating_sub(panel_rows) / 2) as f32 * cell_h;

            let title = prompt
                .custom_title
                .clone()
                .unwrap_or_else(|| match prompt.kind {
                    TuiPathPromptKind::Open {
                        directories: true, ..
                    } => i18n.t("tui_path_prompt_title_folder", &[]),
                    TuiPathPromptKind::Open { .. } => i18n.t("tui_path_prompt_title_open", &[]),
                    TuiPathPromptKind::Save { .. } => i18n.t("tui_path_prompt_title_save", &[]),
                });
            let hint = i18n.t("tui_path_prompt_hint", &[]);
            let placeholder = i18n.t("tui_path_prompt_placeholder", &[]);
            let confirm = i18n.t("tui_path_prompt_confirm", &[]);
            let cancel = i18n.t("tui_path_prompt_cancel", &[]);
            let (status_text, status_color) = match &prompt.error {
                Some(error) => (error.clone(), theme.danger),
                None => (hint, theme.muted_foreground),
            };

            let focus = prompt.focus.clone();
            let editor_confirm = cx.entity();
            let editor_cancel_button = cx.entity();
            let editor_cancel_backdrop = cx.entity();
            let editor_key = cx.entity();
            let row = |height: f32| div().h(px(height)).flex_shrink_0();

            // 单行输入：按字符格自绘文本 + 块状光标，避免框架输入框的固定高度溢出。
            let capacity = panel_cols.saturating_sub(4).max(8);
            let chars: Vec<char> = prompt.value.chars().collect();
            let cursor_idx = prompt.value[..prompt.cursor.min(prompt.value.len())]
                .chars()
                .count()
                .min(chars.len());
            let text_cap = capacity.saturating_sub(1).max(1);
            let (start, end) = if chars.len() <= text_cap {
                (0, chars.len())
            } else {
                let mut start = cursor_idx.saturating_sub(text_cap / 2);
                if start + text_cap > chars.len() {
                    start = chars.len() - text_cap;
                }
                (start, start + text_cap)
            };
            let cursor_at = cursor_idx.clamp(start, end);
            // 字符格终端无法画半格宽的竖条，整格反色块在单行输入框里显得过高过长；
            // 用下划线光标（Text 模式映射为 SGR 4）保持字符格对齐且视觉更轻盈。
            let cursor_cell = move |ch: String| {
                div()
                    .w(px(cell_w))
                    .h(px(cell_h))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.foreground)
                    .underline()
                    .child(ch)
            };
            let field_content: AnyElement = if prompt.value.is_empty() {
                div()
                    .flex()
                    .items_center()
                    .h(px(cell_h))
                    .child(cursor_cell(" ".to_string()))
                    .child(div().text_color(theme.muted_foreground).child(placeholder))
                    .into_any_element()
            } else {
                let before: String = chars[start..cursor_at].iter().collect();
                let cursor_ch = chars.get(cursor_at).copied().unwrap_or(' ');
                let after_start = if cursor_at < end {
                    cursor_at + 1
                } else {
                    cursor_at
                };
                let after: String = if after_start < end {
                    chars[after_start..end].iter().collect()
                } else {
                    String::new()
                };
                div()
                    .flex()
                    .items_center()
                    .h(px(cell_h))
                    .when(!before.is_empty(), |this| this.child(before))
                    .child(cursor_cell(cursor_ch.to_string()))
                    .when(!after.is_empty(), |this| this.child(after))
                    .into_any_element()
            };

            let panel = div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(panel_cols as f32 * cell_w))
                .h(px(panel_rows as f32 * cell_h))
                .bg(theme.popover)
                .border(px(1.0))
                .border_color(theme.border)
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(row(cell_h))
                .child(
                    row(cell_h)
                        .flex()
                        .items_center()
                        .px(px(cell_w))
                        .text_size(px(14.0))
                        .line_height(relative(1.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title),
                )
                .child(
                    row(cell_h * 2.0).flex().items_start().px(px(cell_w)).child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .h(px(cell_h * 2.0))
                            .flex()
                            .items_start()
                            .px(px(cell_w))
                            .overflow_hidden()
                            .bg(theme.secondary)
                            .text_size(px(14.0))
                            .text_color(theme.foreground)
                            .child(field_content),
                    ),
                )
                .child(
                    row(cell_h)
                        .flex()
                        .items_center()
                        .px(px(cell_w))
                        .text_size(px(13.0))
                        .line_height(relative(1.0))
                        .text_color(status_color)
                        .child(status_text),
                )
                .child(row(cell_h))
                .child(
                    // 按钮占两行字符格：字符格终端下基线会落到声明高度之外，
                    // 单行按钮的「确定/取消」会掉到按钮下方（深色文字贴深色背景，
                    // 几乎看不见也点不准）。两行高度 + 顶部对齐 + 紧凑行高确保
                    // 文字稳定落在色块内，同时把点击热区扩大到 10×2 格。
                    row(cell_h * 2.0)
                        .flex()
                        .items_start()
                        .justify_end()
                        .px(px(cell_w))
                        .gap(px(cell_w))
                        .child(
                            div()
                                .id("tui-path-cancel")
                                .w(px(cell_w * 10.0))
                                .h(px(cell_h * 2.0))
                                .flex()
                                .items_start()
                                .justify_center()
                                .pt(px(cell_h * 0.25))
                                .bg(theme.button_secondary)
                                .border_1()
                                .border_color(theme.border)
                                .text_color(theme.button_secondary_foreground)
                                .cursor_pointer()
                                .text_size(px(14.0))
                                .line_height(relative(1.0))
                                .child(cancel)
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    cx.stop_propagation();
                                    editor_cancel_button.update(cx, |editor, cx| {
                                        editor.cancel_tui_path_prompt(window, cx);
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id("tui-path-confirm")
                                .w(px(cell_w * 10.0))
                                .h(px(cell_h * 2.0))
                                .flex()
                                .items_start()
                                .justify_center()
                                .pt(px(cell_h * 0.25))
                                .bg(theme.button_primary)
                                .text_color(theme.button_primary_foreground)
                                .cursor_pointer()
                                .text_size(px(14.0))
                                .line_height(relative(1.0))
                                .child(confirm)
                                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                    cx.stop_propagation();
                                    editor_confirm.update(cx, |editor, cx| {
                                        editor.confirm_tui_path_prompt(window, cx);
                                    });
                                }),
                        ),
                );

            Some(
                div()
                    .id("tui-path-prompt-overlay")
                    .track_focus(&focus)
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(hsla(0.0, 0.0, 0.0, 0.35))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        editor_cancel_backdrop.update(cx, |editor, cx| {
                            editor.cancel_tui_path_prompt(window, cx);
                        });
                    })
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        cx.stop_propagation();
                        let keystroke = event.keystroke.clone();
                        editor_key.update(cx, |editor, cx| {
                            editor.handle_tui_path_key(&keystroke, window, cx);
                        });
                    })
                    .child(panel)
                    .into_any_element(),
            )
        }
    }

    /// 关闭浮层后把焦点交还打开前聚焦的元素；没有则清空焦点。
    fn restore_prompt_focus(restore_focus: Option<FocusHandle>, window: &mut Window, cx: &mut App) {
        if let Some(handle) = restore_focus {
            handle.focus(window, cx);
        } else {
            window.blur();
        }
    }

    fn prev_char_boundary(value: &str, cursor: usize) -> Option<usize> {
        if cursor == 0 {
            return None;
        }
        let mut index = cursor.min(value.len());
        while index > 0 {
            index -= 1;
            if value.is_char_boundary(index) {
                return Some(index);
            }
        }
        None
    }

    fn next_char_boundary(value: &str, cursor: usize) -> Option<usize> {
        if cursor >= value.len() {
            return None;
        }
        let mut index = cursor + 1;
        while index < value.len() && !value.is_char_boundary(index) {
            index += 1;
        }
        Some(index.min(value.len()))
    }

    fn is_named_key(key: &str) -> bool {
        matches!(
            key,
            "tab"
                | "up"
                | "down"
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

    /// 解析输入框里的路径：去引号、展开 `~`、相对路径按当前目录补全。
    ///
    /// TUI Vim 的 `:w <path>` / `:e <path>` 也复用同一套解析。
    pub(crate) fn resolve_tui_path(raw: &str) -> PathBuf {
        let mut text = raw.trim();
        if text.len() >= 2
            && ((text.starts_with('"') && text.ends_with('"'))
                || (text.starts_with('\'') && text.ends_with('\'')))
        {
            text = &text[1..text.len() - 1];
        }
        let expanded = if text == "~" {
            home_dir()
        } else if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            home_dir().map(|home| home.join(rest))
        } else {
            None
        };
        let path = expanded.unwrap_or_else(|| PathBuf::from(text));
        let resolved = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .map(|dir| dir.join(&path))
                .unwrap_or(path)
        };
        crate::components::markdown::image::normalize_wsl_mnt_drive(&resolved)
    }

    fn home_dir() -> Option<PathBuf> {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }
}

#[cfg(all(feature = "tui", not(target_os = "android")))]
pub(crate) use tui_impl::{TuiPathPrompt, resolve_tui_path};

#[cfg(all(feature = "tui", not(target_os = "android")))]
fn spawn_tui_prompt(
    cx: &mut App,
    open: impl FnOnce(&mut crate::editor::Editor, &mut Window, &mut Context<crate::editor::Editor>)
    + 'static,
) {
    cx.spawn(async move |cx| {
        cx.update(move |cx| {
            let Some(window_handle) = cx.active_window() else {
                return;
            };
            let _ = window_handle.update(cx, |root_view, window, app| {
                let Some(editor) = crate::app_menu::active_editor_entity_from_root(root_view, app)
                else {
                    return;
                };
                editor.update(app, |editor, cx| open(editor, window, cx));
            });
        });
    })
    .detach();
}
