//! 移动端（Android）专属界面：顶栏、底部工具条与底部弹层。
//!
//! 桌面端的标题栏文字菜单依赖悬停展开子菜单、按钮命中区只有 24px，键盘快捷键
//! 在触摸屏上也没有物理按键可用。这里为 Android 提供一套触摸优先的入口：
//! 顶栏（文档标题 + 撤销/重做/保存）、底部工具条（菜单入口 + 格式/插入/段落/
//! 查找/视图）以及从底部弹出的 `BottomSheet` 菜单，动作直接复用编辑器的既有处理器。

use rgpui::components::{AppBar, BottomSheet, BottomSheetSize, ListTile};
use rgpui::prelude::FluentBuilder as _;
use rgpui::*;

use super::Editor;
use super::context_menu::can_convert_paragraph_kind;
use crate::components::{
    BlockKind, CheckForUpdates, CloseWindow, ConvertParagraph, InlineFormat, InsertBulletedList,
    InsertCodeBlock, InsertImage, InsertLink, InsertMathBlock, InsertNumberedList,
    InsertParagraphAbove, InsertParagraphBelow, InsertQuote, InsertSeparator, InsertTable,
    InsertTaskList, NewWindow, NoRecentFiles, OpenPreferences, QuitApplication,
};
use crate::i18n::I18nSnapshot;

/// 移动端底部弹层当前展示的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MobileSheetKind {
    /// 应用菜单：文件/语言/主题/帮助（把 `MobileMenus` 的子菜单扁平化）。
    Menu,
    /// 行内格式：加粗/斜体/下划线/行内代码/链接。
    Format,
    /// 插入块：图片/链接/表格/代码块/公式/图表/列表等。
    Insert,
    /// 段落类型转换：一级到六级标题与普通段落。
    Paragraph,
    /// 视图与面板：源码/渲染切换、查找、工作区、大纲。
    View,
}

/// 弹层动作回调形状：与编辑器既有 `on_*` 处理器解耦，直接接收窗口与上下文。
type MobileOp = fn(&mut Editor, &mut Window, &mut Context<Editor>);

/// 底部安全区高度：键盘展开时系统 `content_rect` 可能已经扣掉键盘高度，
/// 再减一次键盘高度避免底部状态栏/弹层被重复垫高出一大片空白。
pub(super) fn bottom_safe_area(window: &Window) -> Pixels {
    let bottom = window.safe_area_insets().bottom;
    #[cfg(target_os = "android")]
    {
        let keyboard = rgpui_android::keyboard_height();
        if keyboard > 0.0 {
            return (bottom - px(keyboard)).max(px(0.0));
        }
    }
    bottom
}

/// 弹层动作项点击闭包：先关闭底部弹层，再在编辑器实体上执行动作。
fn mobile_action_click(
    editor: Entity<Editor>,
    op: MobileOp,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + Send + Sync + 'static {
    move |_event: &ClickEvent, window: &mut Window, cx: &mut App| {
        editor.update(cx, |editor, cx| {
            editor.mobile_sheet = None;
            op(editor, window, cx);
            cx.notify();
        });
    }
}

fn op_open_menu_sheet(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.open_mobile_sheet(MobileSheetKind::Menu, cx);
}

fn op_open_format_sheet(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.open_mobile_sheet(MobileSheetKind::Format, cx);
}

fn op_open_insert_sheet(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.open_mobile_sheet(MobileSheetKind::Insert, cx);
}

fn op_open_paragraph_sheet(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.open_mobile_sheet(MobileSheetKind::Paragraph, cx);
}

fn op_open_view_sheet(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.open_mobile_sheet(MobileSheetKind::View, cx);
}

fn op_undo(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.undo_document(cx);
}

fn op_redo(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.redo_document(cx);
}

fn op_save(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.request_save_document(cx);
}

fn op_find(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.open_find_bar(window, cx);
}

fn op_toggle_view(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.toggle_view_mode_from_ui(cx);
}

fn op_toggle_workspace(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.toggle_workspace_drawer(window, cx);
}

fn op_toggle_outline(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.toggle_outline_panel(cx);
}

fn op_format_bold(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.apply_inline_format_to_focused_block(InlineFormat::Bold, cx);
}

fn op_format_italic(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.apply_inline_format_to_focused_block(InlineFormat::Italic, cx);
}

fn op_format_underline(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.apply_inline_format_to_focused_block(InlineFormat::Underline, cx);
}

fn op_format_code(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.apply_inline_format_to_focused_block(InlineFormat::Code, cx);
}

fn op_insert_link(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_link_action(&InsertLink, window, cx);
}

fn op_insert_image(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_image_action(&InsertImage, window, cx);
}

fn op_insert_table(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_table_action(&InsertTable, window, cx);
}

fn op_insert_code_block(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_code_block_action(&InsertCodeBlock, window, cx);
}

fn op_insert_math_block(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_math_block_action(&InsertMathBlock, window, cx);
}

fn op_insert_mermaid(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.mobile_insert_mermaid(window, cx);
}

fn op_insert_separator(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_separator_action(&InsertSeparator, window, cx);
}

fn op_insert_quote(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_quote_action(&InsertQuote, window, cx);
}

fn op_insert_bulleted_list(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_bulleted_list_action(&InsertBulletedList, window, cx);
}

fn op_insert_numbered_list(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_numbered_list_action(&InsertNumberedList, window, cx);
}

fn op_insert_task_list(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_task_list_action(&InsertTaskList, window, cx);
}

fn op_insert_paragraph_above(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_paragraph_above_action(&InsertParagraphAbove, window, cx);
}

fn op_insert_paragraph_below(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_insert_paragraph_below_action(&InsertParagraphBelow, window, cx);
}

fn op_convert_paragraph(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.on_convert_paragraph_action(&ConvertParagraph, window, cx);
}

/// 生成「转为 N 级标题」的移动端处理器。
fn op_convert_heading(level: u8) -> MobileOp {
    match level {
        1 => |editor, window, cx| {
            editor.on_convert_heading_1_action(&crate::components::ConvertHeading1, window, cx)
        },
        2 => |editor, window, cx| {
            editor.on_convert_heading_2_action(&crate::components::ConvertHeading2, window, cx)
        },
        3 => |editor, window, cx| {
            editor.on_convert_heading_3_action(&crate::components::ConvertHeading3, window, cx)
        },
        4 => |editor, window, cx| {
            editor.on_convert_heading_4_action(&crate::components::ConvertHeading4, window, cx)
        },
        5 => |editor, window, cx| {
            editor.on_convert_heading_5_action(&crate::components::ConvertHeading5, window, cx)
        },
        _ => |editor, window, cx| {
            editor.on_convert_heading_6_action(&crate::components::ConvertHeading6, window, cx)
        },
    }
}

/// 弹层标题。
fn sheet_title(kind: MobileSheetKind, i18n: &I18nSnapshot) -> String {
    match kind {
        MobileSheetKind::Menu => i18n.t("mobile_menu_title", &[]),
        MobileSheetKind::Format => i18n.t("mobile_format_title", &[]),
        MobileSheetKind::Insert => i18n.t("context_insert", &[]),
        MobileSheetKind::Paragraph => i18n.t("context_paragraph", &[]),
        MobileSheetKind::View => i18n.t("mobile_view_title", &[]),
    }
}

/// 弹层内一个动作项：整行宽列表项（左对齐、带触摸高度），点击后关闭弹层并执行 `op`。
///
/// 不用 `Button` 是因为按钮内部固定 `justify_center`，`justify_start` 无法把
/// 菜单文字靠左排；`ListTile` 本身就是移动端左对齐列表行，选中态用尾部对勾表示。
fn sheet_action_item(
    id: usize,
    label: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    editor: &Entity<Editor>,
    op: MobileOp,
) -> AnyElement {
    ListTile::new(("mobile-sheet-item", id), label)
        .when(selected, |tile| tile.trailing_icon(IconName::Check))
        .disabled(disabled)
        .on_click(mobile_action_click(editor.clone(), op))
        .into_any_element()
}

/// 弹层内分组标题。
fn sheet_section_header(label: &str, theme: &Theme) -> AnyElement {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(4.0))
        .pt(px(10.0))
        .pb(px(2.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.muted_foreground)
        .child(label.to_string())
        .into_any_element()
}

/// 弹层内分隔线。
fn sheet_divider(theme: &Theme) -> AnyElement {
    div()
        .w_full()
        .flex_shrink_0()
        .h(px(1.0))
        .my(px(4.0))
        .bg(theme.border)
        .into_any_element()
}

/// 桌面专属菜单动作：Android 只有单窗口且没有桌面更新器/独立偏好窗口，
/// 这些项在移动端菜单弹层里隐藏，避免点了无效或打开第二个窗口。
fn is_desktop_only_menu_action(action: &dyn Action) -> bool {
    let any = action.as_any();
    any.is::<NewWindow>()
        || any.is::<CloseWindow>()
        || any.is::<QuitApplication>()
        || any.is::<OpenPreferences>()
        || any.is::<CheckForUpdates>()
}

/// 读取 Android 自绘菜单的数据源；未登记时返回空列表。
///
/// 平台层在 Android 上不保存原生菜单（`cx.get_menus()` 恒为 `None`），
/// 菜单由 `app_menu::install_menus` 转成 `OwnedMenu` 存进 `MobileMenus`。
fn mobile_menus(cx: &App) -> Vec<OwnedMenu> {
    cx.try_global::<crate::app_menu::MobileMenus>()
        .map(|menus| menus.0.clone())
        .unwrap_or_default()
}

/// 是否有可展示的应用菜单（决定底部工具条是否出现菜单入口）。
fn has_mobile_menus(cx: &App) -> bool {
    cx.try_global::<crate::app_menu::MobileMenus>()
        .is_some_and(|menus| !menus.0.is_empty())
}

/// 把应用菜单的一个菜单项（含子菜单）扁平化为弹层行。
fn push_owned_menu_sheet_items(
    out: &mut Vec<AnyElement>,
    item: &OwnedMenuItem,
    editor: &Entity<Editor>,
    theme: &Theme,
    row_id: &mut usize,
) {
    match item {
        OwnedMenuItem::Separator => out.push(sheet_divider(theme)),
        OwnedMenuItem::Action {
            name,
            action,
            checked,
            disabled,
            ..
        } => {
            if is_desktop_only_menu_action(action.as_ref()) {
                return;
            }
            let disabled = *disabled || action.as_ref().as_any().is::<NoRecentFiles>();
            let id = *row_id;
            *row_id += 1;
            // `dyn Action` 只保证 `Send` 不保证 `Sync`，点击闭包要求
            // `Send + Sync`，用互斥锁包一层把动作安全地跨线程共享。
            let action = std::sync::Mutex::new(action.boxed_clone());
            let editor = editor.clone();
            out.push(
                ListTile::new(("mobile-menu-item", id), name.clone())
                    .when(*checked, |tile| tile.trailing_icon(IconName::Check))
                    .disabled(disabled)
                    .on_click(
                        move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                            editor.update(cx, |editor, cx| {
                                editor.mobile_sheet = None;
                                cx.notify();
                            });
                            let action = action
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            crate::app_menu::dispatch_menu_action(action.as_ref(), cx);
                        },
                    )
                    .into_any_element(),
            );
        }
        OwnedMenuItem::Submenu(submenu) => {
            out.push(sheet_section_header(&submenu.name, theme));
            for child in &submenu.items {
                push_owned_menu_sheet_items(out, child, editor, theme, row_id);
            }
        }
        // 系统菜单只存在于 macOS 原生栏，窗内与移动端不会遇到。
        OwnedMenuItem::SystemMenu(_) => {}
    }
}

impl Editor {
    /// 关闭移动端底部弹层，返回是否确实关闭了一个弹层。
    pub(super) fn dismiss_mobile_overlays(&mut self, cx: &mut Context<Self>) -> bool {
        if self.mobile_sheet.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// 打开指定底部弹层（已打开其它弹层时直接切换）。
    fn open_mobile_sheet(&mut self, kind: MobileSheetKind, cx: &mut Context<Self>) {
        if self.mobile_sheet != Some(kind) {
            self.mobile_sheet = Some(kind);
            cx.notify();
        }
    }

    /// 顶栏文档标题：文件名（无路径时显示「未命名」），未保存时带脏标记。
    ///
    /// AppBar 的标题区不裁剪文本，按视口宽度预留按钮空间后截断到可显示字数，
    /// 避免长文件名在窄屏顶栏折行溢出。
    fn mobile_document_title(&self, i18n: &I18nSnapshot, viewport_width: f32) -> String {
        let base = self
            .file_path
            .as_deref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| i18n.t("mobile_untitled", &[]));
        let dirty_marker = i18n.t("win_dirty_marker", &[]);
        let title = if self.document_dirty && !dirty_marker.is_empty() {
            format!("{dirty_marker} {base}")
        } else {
            base
        };
        // 顶栏左右内边距 12×2 + 撤销/重做/保存三个 44pt 图标按钮 + 三个 12px 间距。
        const RESERVED_WIDTH: f32 = 12.0 * 2.0 + 44.0 * 3.0 + 12.0 * 3.0;
        const TITLE_FONT_SIZE: f32 = 16.0;
        let max_chars =
            (((viewport_width - RESERVED_WIDTH) / TITLE_FONT_SIZE).floor() as usize).clamp(6, 24);
        if title.chars().count() > max_chars {
            let mut truncated: String = title.chars().take(max_chars.saturating_sub(1)).collect();
            truncated.push('…');
            truncated
        } else {
            title
        }
    }

    /// 渲染 Android 顶栏：文档标题 + 撤销/重做/保存图标按钮（菜单入口在底部工具条）。
    pub(super) fn render_mobile_top_bar(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = cx.entity();
        let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
        let can_undo = !self.undo_history.is_empty();
        let can_redo = !self.redo_history.is_empty();
        AppBar::new("android-app-bar")
            .bg(theme.title_bar)
            .title(self.mobile_document_title(i18n, viewport_width))
            .action(
                Button::new("mobile-undo-button")
                    .icon(IconName::Undo2)
                    .aria_label(i18n.t("keys_undo", &[]))
                    .ghost()
                    .disabled(!can_undo)
                    .on_click(mobile_action_click(editor.clone(), op_undo)),
            )
            .action(
                Button::new("mobile-redo-button")
                    .icon(IconName::Redo2)
                    .aria_label(i18n.t("keys_redo", &[]))
                    .ghost()
                    .disabled(!can_redo)
                    .on_click(mobile_action_click(editor.clone(), op_redo)),
            )
            .action(
                Button::new("mobile-save-button")
                    .icon(IconName::Check)
                    .aria_label(i18n.t("menu_file_save", &[]))
                    .ghost()
                    .on_click(mobile_action_click(editor.clone(), op_save)),
            )
            .into_any_element()
    }

    /// 渲染 Android 底部工具条：菜单入口 + 格式/插入/段落/查找/视图。
    pub(super) fn render_mobile_bottom_toolbar(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = cx.entity();
        let entries: [(String, MobileOp); 5] = [
            (i18n.t("mobile_format_title", &[]), op_open_format_sheet),
            (i18n.t("context_insert", &[]), op_open_insert_sheet),
            (i18n.t("context_paragraph", &[]), op_open_paragraph_sheet),
            (i18n.t("find_label", &[]), op_find),
            (i18n.t("mobile_view_title", &[]), op_open_view_sheet),
        ];
        let mut bar = h_flex()
            .id("mobile-bottom-toolbar")
            .w_full()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(2.0))
            .px(px(6.0))
            .py(px(2.0))
            .bg(theme.status_bar)
            .border_t_1()
            .border_color(theme.border);
        // 应用菜单（文件/语言/主题/帮助）入口：顶栏留给标题与撤销/重做/保存，
        // 菜单按钮放底部工具条左端，图标按钮在移动端自动撑到 44pt 命中区。
        if has_mobile_menus(cx) {
            bar = bar.child(
                Button::new("mobile-menu-button")
                    .icon(IconName::Menu)
                    .aria_label(i18n.t("mobile_menu_title", &[]))
                    .ghost()
                    .on_click(mobile_action_click(editor.clone(), op_open_menu_sheet)),
            );
        }
        bar.children(entries.into_iter().enumerate().map(|(index, (label, op))| {
            Button::new(("mobile-toolbar-button", index))
                .label(label)
                .ghost()
                .on_click(mobile_action_click(editor.clone(), op))
                .into_any_element()
        }))
        .into_any_element()
    }

    /// 渲染当前打开的移动端底部弹层（无弹层时返回 `None`）。
    pub(super) fn render_mobile_sheet(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let kind = self.mobile_sheet?;
        let editor = cx.entity();
        let items = self.mobile_sheet_items(kind, &editor, theme, i18n, cx);
        let close_label = i18n.t("find_close", &[]);
        let close_editor = editor.clone();
        let viewport_height = f32::from(window.viewport_size().height.max(px(1.0)));
        let sheet_height = (viewport_height * 0.62).clamp(220.0, 560.0);
        let bottom_inset = bottom_safe_area(window);
        let sheet = BottomSheet::new()
            .size(BottomSheetSize::Custom)
            .height(px(sheet_height))
            .title(sheet_title(kind, i18n))
            .actions(
                Button::new("mobile-sheet-close")
                    .label(close_label)
                    .secondary()
                    .compact()
                    .on_click(mobile_action_click(close_editor.clone(), op_noop)),
            )
            .content(
                // 用 `overflow_y_scrollbar()`（`Scrollable` 包装）而不是裸 `overflow_y_scroll`：
                // 前者由 `Scrollable` 维护受跟踪的滚动句柄并限制单轴滚动，触摸拖动才能滚动。
                div()
                    .w_full()
                    .h_full()
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(16.0))
                    .pt(px(10.0))
                    .pb(px(16.0) + bottom_inset)
                    .children(items),
            )
            .on_close(move |_window, cx| {
                close_editor.update(cx, |editor, cx| {
                    if editor.mobile_sheet.take().is_some() {
                        cx.notify();
                    }
                });
            });
        Some(sheet.into_any_element())
    }

    /// 按弹层种类组装条目。
    fn mobile_sheet_items(
        &self,
        kind: MobileSheetKind,
        editor: &Entity<Editor>,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        match kind {
            MobileSheetKind::Menu => self.mobile_menu_sheet_items(editor, theme, cx),
            MobileSheetKind::Format => self.mobile_format_sheet_items(editor, theme, i18n, cx),
            MobileSheetKind::Insert => self.mobile_insert_sheet_items(editor, i18n),
            MobileSheetKind::Paragraph => {
                self.mobile_paragraph_sheet_items(editor, theme, i18n, cx)
            }
            MobileSheetKind::View => self.mobile_view_sheet_items(editor, theme, i18n),
        }
    }

    /// 应用菜单弹层：把 `MobileMenus` 的顶层菜单与子菜单扁平化成分组列表。
    fn mobile_menu_sheet_items(
        &self,
        editor: &Entity<Editor>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let menus = mobile_menus(cx);
        if menus.is_empty() {
            return Vec::new();
        }
        let mut items = Vec::new();
        let mut row_id = 0usize;
        for menu in menus.iter() {
            items.push(sheet_section_header(&menu.name, theme));
            for item in &menu.items {
                push_owned_menu_sheet_items(&mut items, item, editor, theme, &mut row_id);
            }
        }
        items
    }

    /// 行内格式弹层：加粗/斜体/下划线/行内代码/链接。
    fn mobile_format_sheet_items(
        &self,
        editor: &Entity<Editor>,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let kind = self.focused_format_kind(cx);
        let has_focused_block = kind.is_some();
        let can_format = kind.is_some_and(|kind| !kind.is_separator());
        vec![
            sheet_action_item(
                0,
                i18n.t("keys_bold_selection", &[]),
                false,
                !can_format,
                editor,
                op_format_bold,
            ),
            sheet_action_item(
                1,
                i18n.t("keys_italic_selection", &[]),
                false,
                !can_format,
                editor,
                op_format_italic,
            ),
            sheet_action_item(
                2,
                i18n.t("keys_underline_selection", &[]),
                false,
                !can_format,
                editor,
                op_format_underline,
            ),
            sheet_action_item(
                3,
                i18n.t("keys_code_selection", &[]),
                false,
                !can_format,
                editor,
                op_format_code,
            ),
            sheet_divider(theme),
            sheet_action_item(
                5,
                i18n.t("keys_insert_link", &[]),
                false,
                !has_focused_block,
                editor,
                op_insert_link,
            ),
        ]
    }

    /// 插入弹层：各类可插入块。
    fn mobile_insert_sheet_items(
        &self,
        editor: &Entity<Editor>,
        i18n: &I18nSnapshot,
    ) -> Vec<AnyElement> {
        let entries: [(String, MobileOp); 13] = [
            (i18n.t("insert_image", &[]), op_insert_image),
            (i18n.t("insert_link", &[]), op_insert_link),
            (i18n.t("context_table", &[]), op_insert_table),
            (i18n.t("insert_code_block", &[]), op_insert_code_block),
            (i18n.t("insert_math", &[]), op_insert_math_block),
            (i18n.t("insert_mermaid", &[]), op_insert_mermaid),
            (i18n.t("insert_separator", &[]), op_insert_separator),
            (
                i18n.t("insert_paragraph_above", &[]),
                op_insert_paragraph_above,
            ),
            (
                i18n.t("insert_paragraph_below", &[]),
                op_insert_paragraph_below,
            ),
            (i18n.t("insert_quote", &[]), op_insert_quote),
            (i18n.t("insert_bulleted_list", &[]), op_insert_bulleted_list),
            (i18n.t("insert_numbered_list", &[]), op_insert_numbered_list),
            (i18n.t("insert_task_list", &[]), op_insert_task_list),
        ];
        entries
            .into_iter()
            .enumerate()
            .map(|(index, (label, op))| sheet_action_item(index, label, false, false, editor, op))
            .collect()
    }

    /// 段落弹层：一级到六级标题与普通段落（标出当前块类型，不可转换时禁用）。
    fn mobile_paragraph_sheet_items(
        &self,
        editor: &Entity<Editor>,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let kind = self.focused_format_kind(cx);
        let can_convert = kind.as_ref().is_some_and(can_convert_paragraph_kind);
        let mut items = Vec::with_capacity(8);
        for level in 1u8..=6 {
            let selected = kind == Some(BlockKind::Heading { level });
            let label = i18n.t(&format!("context_heading_{level}"), &[]);
            items.push(sheet_action_item(
                level as usize - 1,
                label,
                selected,
                !can_convert,
                editor,
                op_convert_heading(level),
            ));
        }
        items.push(sheet_divider(theme));
        items.push(sheet_action_item(
            6,
            i18n.t("context_paragraph", &[]),
            kind == Some(BlockKind::Paragraph),
            !can_convert,
            editor,
            op_convert_paragraph,
        ));
        items
    }

    /// 视图弹层：源码/渲染切换、查找、工作区与大纲。
    fn mobile_view_sheet_items(
        &self,
        editor: &Entity<Editor>,
        theme: &Theme,
        i18n: &I18nSnapshot,
    ) -> Vec<AnyElement> {
        let mode_label = match self.view_mode {
            super::ViewMode::Source => i18n.t("status_mode_rendered", &[]),
            super::ViewMode::Rendered => i18n.t("status_mode_source", &[]),
        };
        vec![
            sheet_action_item(0, mode_label, false, false, editor, op_toggle_view),
            sheet_action_item(
                1,
                i18n.t("keys_find_in_document", &[]),
                false,
                false,
                editor,
                op_find,
            ),
            sheet_divider(theme),
            sheet_action_item(
                3,
                i18n.t("status_files", &[]),
                self.workspace.is_open,
                false,
                editor,
                op_toggle_workspace,
            ),
            sheet_action_item(
                4,
                i18n.t("status_outline", &[]),
                self.workspace.outline_panel_open,
                false,
                editor,
                op_toggle_outline,
            ),
        ]
    }

    /// 渲染移动端窄屏下的侧栏覆盖层（工作区文件树或大纲），点遮罩空白处收起。
    pub(super) fn render_mobile_side_panel(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
        let panel_width = (viewport_width * 0.86).clamp(240.0, 360.0);
        let panel = if self.workspace.is_open {
            self.render_workspace_panel(theme, i18n, panel_width, window, cx)
        } else if self.workspace.outline_panel_open {
            self.render_outline_sidebar(theme, i18n, panel_width, cx)
        } else {
            None
        }?;
        Some(
            div()
                .id("mobile-side-panel-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .bg(theme.overlay)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(Self::on_mobile_side_panel_backdrop),
                )
                .child(
                    div()
                        .h_full()
                        .flex()
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .child(panel),
                )
                .into_any_element(),
        )
    }

    /// 点击侧栏遮罩空白处：收起当前打开的侧栏。
    fn on_mobile_side_panel_backdrop(
        &mut self,
        _event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.is_open {
            self.toggle_workspace_drawer(window, cx);
        } else if self.workspace.outline_panel_open {
            self.toggle_outline_panel(cx);
        }
    }
}

/// 占位动作：关闭弹层由点击闭包统一完成，无需额外逻辑。
fn op_noop(_editor: &mut Editor, _window: &mut Window, _cx: &mut Context<Editor>) {}
