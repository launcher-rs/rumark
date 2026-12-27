//! 移动端（Android）专属界面：顶栏、底部工具条与底部弹层。
//!
//! 桌面端的标题栏文字菜单依赖悬停展开子菜单、按钮命中区只有 24px，键盘快捷键
//! 在触摸屏上也没有物理按键可用。这里为 Android 提供一套触摸优先的入口：
//! 顶栏（文档标题 + 撤销/重做/保存）、底部工具条（菜单入口 + 格式/插入/段落/
//! 查找/视图）以及从底部弹出的 `BottomSheet` 菜单，动作直接复用编辑器的既有处理器。

use rgpui::components::{AppBar, BottomSheet, BottomSheetSize, ListTile};
use rgpui::input_ui::{InputState, TextArea};
use rgpui::prelude::FluentBuilder as _;
use rgpui::*;

use super::Editor;
use super::context_menu::can_convert_paragraph_kind;
use crate::components::{
    BlockKind, CloseWindow, ConvertParagraph, InlineFormat, InsertBulletedList, InsertCodeBlock,
    InsertImage, InsertLink, InsertMathBlock, InsertNumberedList, InsertParagraphAbove,
    InsertParagraphBelow, InsertQuote, InsertSeparator, InsertTable, InsertTaskList, NewWindow,
    NoRecentFiles, OpenPreferences,
};
use crate::i18n::I18nSnapshot;
use crate::theme::ThemeDimensions;

/// 移动端底部弹层当前展示的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MobileSheetKind {
    /// 应用菜单：文件/视图/语言/主题/帮助，按层级下钻，不一次展开全部子菜单。
    Menu,
    /// 行内格式：加粗/斜体/下划线/行内代码/链接。
    Format,
    /// 插入块：图片/链接/表格/代码块/公式/图表/列表等。
    Insert,
    /// 段落类型转换：一级到六级标题与普通段落。
    Paragraph,
    /// 视图与面板：源码/渲染切换、查找、工作区、大纲。
    View,
    /// 设置：GitHub 更新镜像源与回退开关（Android 无独立偏好窗口，在弹层内编辑）。
    Settings,
}

/// 弹层动作回调形状：与编辑器既有 `on_*` 处理器解耦，直接接收窗口与上下文。
type MobileOp = fn(&mut Editor, &mut Window, &mut Context<Editor>);

/// 软键盘是否展开（仅 Android 有系统软键盘状态；其它平台恒为 false）。
///
/// 优先看 Java 桥回传的高度；连续切换焦点时框架 hide/show 会让该值短暂归零，
/// 此时用「窗口全高 - 可绘制视口高」兜底判断键盘是否仍在占位。
#[cfg(target_os = "android")]
fn soft_keyboard_visible(window: &Window) -> bool {
    if rgpui_android::keyboard_height() > 0.0 {
        return true;
    }
    let full = f32::from(window.bounds().size.height.max(px(1.0)));
    let viewport = f32::from(window.viewport_size().height.max(px(1.0)));
    full - viewport > 100.0
}

#[cfg(not(target_os = "android"))]
fn soft_keyboard_visible(_window: &Window) -> bool {
    false
}

/// 快捷栏按钮内容：短符号或内置图标，代替占宽度的中文文字。
enum QuickGlyph {
    Text(&'static str),
    Icon(IconName),
}

/// 快捷栏动作点击：执行动作但不关闭快捷栏、不主动收起软键盘。
fn mobile_quick_action_click(
    editor: Entity<Editor>,
    op: MobileOp,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + Send + Sync + 'static {
    move |_event: &ClickEvent, window: &mut Window, cx: &mut App| {
        editor.update(cx, |editor, cx| {
            op(editor, window, cx);
            cx.notify();
        });
    }
}

/// 切换移动端分类面板：键盘展开时在工具条上方显示横向快捷栏（不打断输入），
/// 否则打开底部弹层。
fn open_mobile_category(
    editor: &mut Editor,
    kind: MobileSheetKind,
    window: &Window,
    cx: &mut Context<Editor>,
) {
    if soft_keyboard_visible(window) {
        if editor.mobile_quick_bar != Some(kind) {
            editor.mobile_quick_bar = Some(kind);
            cx.notify();
        }
    } else {
        editor.mobile_quick_bar = None;
        editor.open_mobile_sheet(kind, cx);
    }
}

/// 快捷栏按钮：符号/图标 + 无障碍标签与提示，触摸时保持输入焦点与软键盘。
fn quick_bar_button(
    id: usize,
    glyph: QuickGlyph,
    label: String,
    selected: bool,
    disabled: bool,
    editor: &Entity<Editor>,
    op: MobileOp,
) -> AnyElement {
    let button = match glyph {
        QuickGlyph::Text(text) => Button::new(("mobile-quick-button", id)).label(text),
        QuickGlyph::Icon(icon) => Button::new(("mobile-quick-button", id)).icon(icon),
    };
    button
        .aria_label(label.clone())
        .tooltip(label)
        .ghost()
        .selected(selected)
        .disabled(disabled)
        .keep_soft_keyboard()
        .on_click(mobile_quick_action_click(editor.clone(), op))
        .into_any_element()
}

/// 底部安全区高度：键盘展开时系统 `content_rect` 可能已经扣掉键盘高度，
/// 再减一次键盘高度避免底部状态栏/弹层被重复垫高出一大片空白。
pub(crate) fn bottom_safe_area(window: &Window) -> Pixels {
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

/// 对话框宽度：窄屏（含 Android）按视口扣掉左右留白收缩，避免固定 460px 溢出屏幕。
pub(crate) fn dialog_width(window: &Window) -> f32 {
    let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
    let default = ThemeDimensions::DEFAULT.dialog_width;
    if cfg!(target_os = "android") || viewport_width < 520.0 {
        default.min((viewport_width - 32.0).max(200.0))
    } else {
        default
    }
}

/// 弹层动作项点击闭包：先关闭底部弹层，再在编辑器实体上执行动作。
fn mobile_action_click(
    editor: Entity<Editor>,
    op: MobileOp,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + Send + Sync + 'static {
    move |_event: &ClickEvent, window: &mut Window, cx: &mut App| {
        editor.update(cx, |editor, cx| {
            editor.close_mobile_sheet();
            op(editor, window, cx);
            cx.notify();
        });
    }
}

fn op_open_menu_sheet(editor: &mut Editor, _window: &mut Window, cx: &mut Context<Editor>) {
    editor.open_mobile_sheet(MobileSheetKind::Menu, cx);
}

fn op_open_format_sheet(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    open_mobile_category(editor, MobileSheetKind::Format, window, cx);
}

fn op_open_insert_sheet(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    open_mobile_category(editor, MobileSheetKind::Insert, window, cx);
}

fn op_open_paragraph_sheet(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    open_mobile_category(editor, MobileSheetKind::Paragraph, window, cx);
}

fn op_open_view_sheet(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    open_mobile_category(editor, MobileSheetKind::View, window, cx);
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

/// 切换移动端编辑/阅读模式。
fn op_toggle_read_mode(editor: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    editor.toggle_read_mode_from_ui(window, cx);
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
        MobileSheetKind::Settings => i18n.t("menu_settings", &[]),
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

/// 把移动端设置页的镜像多行文本写入全局偏好并持久化。
fn save_mobile_mirrors(cx: &mut App, input: &Entity<InputState>, use_mirrors: bool) {
    let text = input.read(cx).value().to_string();
    let mirrors: Vec<String> = text
        .lines()
        .map(|line| line.trim().trim_end_matches('/').to_string())
        .filter(|line| !line.is_empty())
        .collect();
    crate::config::EditorSettings::set_update_mirrors(cx, mirrors, use_mirrors);
}

/// 桌面专属菜单动作：Android 只有单窗口且没有独立偏好窗口，
/// 这些项在移动端菜单弹层里隐藏，避免点了无效或打开第二个窗口。
/// 检查更新在 Android 走 APK 下载 + 系统安装器，因此保留。
///
/// 退出应用不在此列：Android 退出会先走未保存确认，结束后由平台层调用
/// `ANativeActivity_finish` 真正结束 Activity（而非只把任务退到后台）。
fn is_desktop_only_menu_action(action: &dyn Action) -> bool {
    let any = action.as_any();
    any.is::<NewWindow>() || any.is::<CloseWindow>() || any.is::<OpenPreferences>()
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

/// 当前菜单下钻层级：根层展示顶层分类，子层展示该分类下的菜单项。
enum MobileMenuLevel<'a> {
    Root(&'a [OwnedMenu]),
    Items {
        title: &'a str,
        items: &'a [OwnedMenuItem],
    },
}

/// 按 `path` 解析当前展示的菜单层级；路径失效时回到根层。
fn resolve_mobile_menu_level<'a>(
    menus: &'a [OwnedMenu],
    path: &[usize],
) -> Option<MobileMenuLevel<'a>> {
    let Some((&first, rest)) = path.split_first() else {
        return Some(MobileMenuLevel::Root(menus));
    };
    let root = menus.get(first)?;
    let mut items = root.items.as_slice();
    let mut title = root.name.as_ref();
    for &index in rest {
        let OwnedMenuItem::Submenu(submenu) = items.get(index)? else {
            return None;
        };
        items = submenu.items.as_slice();
        title = submenu.name.as_ref();
    }
    Some(MobileMenuLevel::Items { title, items })
}

/// 进入下一级菜单的行：右侧箭头提示可下钻。
fn mobile_menu_nav_row(
    id: usize,
    label: impl Into<SharedString>,
    path: Vec<usize>,
    editor: &Entity<Editor>,
) -> AnyElement {
    let editor = editor.clone();
    ListTile::new(("mobile-menu-item", id), label)
        .trailing_icon(IconName::ChevronRight)
        .on_click(
            move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                editor.update(cx, |editor, cx| {
                    editor.mobile_menu_path = path.clone();
                    cx.notify();
                });
            },
        )
        .into_any_element()
}

/// 把当前层级的一组菜单项转成弹层行；子菜单只显示入口行，点按才进入。
fn push_mobile_menu_items(
    out: &mut Vec<AnyElement>,
    items: &[OwnedMenuItem],
    parent_path: &[usize],
    editor: &Entity<Editor>,
    theme: &Theme,
    row_id: &mut usize,
) {
    for (index, item) in items.iter().enumerate() {
        let id = *row_id;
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
                    continue;
                }
                *row_id += 1;
                let disabled = *disabled || action.as_ref().as_any().is::<NoRecentFiles>();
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
                                    editor.close_mobile_sheet();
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
                *row_id += 1;
                let mut path = parent_path.to_vec();
                path.push(index);
                out.push(mobile_menu_nav_row(id, submenu.name.clone(), path, editor));
            }
            // 系统菜单只存在于 macOS 原生栏，窗内与移动端不会遇到。
            OwnedMenuItem::SystemMenu(_) => {}
        }
    }
}

impl Editor {
    /// 切换移动端阅读/编辑模式。
    ///
    /// 进入阅读模式时记录当前编辑焦点并收起软键盘，正文覆盖只允许滚动的
    /// 拦截层，阅读/滑动不会聚焦块、改写选区或误触任务框等编辑控件；
    /// 切回编辑模式时恢复原块焦点并重新滚动到光标处。
    pub(super) fn toggle_read_mode_from_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_mode {
            self.read_mode = false;
            let restore = self
                .read_mode_restore_focus
                .take()
                .filter(|id| self.focusable_entity_by_id(*id).is_some())
                .or_else(|| self.first_focusable_entity_id(cx));
            if let Some(id) = restore {
                self.focus_block(id);
            }
        } else {
            let focused = self.focused_edit_target_entity_id(window, cx);
            self.read_mode_restore_focus = focused.or(self.active_entity_id).or(self.pending_focus);
            self.read_mode = true;
            self.pending_focus = None;
            self.close_mobile_sheet();
            self.mobile_quick_bar = None;
            self.end_block_pointer_selection_sessions(cx);
            self.clear_cross_block_selection(cx);
            window.blur();
        }
        cx.notify();
    }

    /// 关闭移动端底部弹层并重置菜单下钻路径。
    pub(super) fn close_mobile_sheet(&mut self) {
        self.mobile_sheet = None;
        self.mobile_menu_path.clear();
    }

    /// 关闭移动端底部弹层/快捷栏，返回是否确实关闭了一个可见浮层。
    pub(super) fn dismiss_mobile_overlays(&mut self, cx: &mut Context<Self>) -> bool {
        let had_sheet = self.mobile_sheet.is_some();
        let had_quick_bar = self.mobile_quick_bar.take().is_some();
        self.close_mobile_sheet();
        let closed_visible_overlay = had_sheet || had_quick_bar;
        if closed_visible_overlay {
            cx.notify();
        }
        closed_visible_overlay
    }

    /// 打开指定底部弹层（已打开其它弹层时直接切换，并重置菜单下钻路径）。
    fn open_mobile_sheet(&mut self, kind: MobileSheetKind, cx: &mut Context<Self>) {
        let had_quick_bar = self.mobile_quick_bar.take().is_some();
        if self.mobile_sheet != Some(kind) || had_quick_bar {
            self.mobile_menu_path.clear();
            self.mobile_sheet = Some(kind);
            cx.notify();
        }
    }

    /// 顶栏「复制排版」直达入口：跳过根层分类，直接展开该一级菜单下的平台选项。
    fn open_mobile_copy_rich_menu(&mut self, cx: &mut Context<Self>) {
        let label = cx
            .global::<crate::i18n::I18nManager>()
            .snapshot()
            .t("menu_copy_rich", &[]);
        let Some(index) = mobile_menus(cx)
            .iter()
            .position(|menu| menu.name.as_ref() == label.as_str())
        else {
            return;
        };
        self.mobile_menu_path = vec![index];
        self.mobile_sheet = Some(MobileSheetKind::Menu);
        self.mobile_quick_bar = None;
        cx.notify();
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
        // 顶栏左右内边距 12×2 + 阅读模式/撤销/重做/保存/复制排版五个 44pt 图标按钮 + 五个 12px 间距。
        const RESERVED_WIDTH: f32 = 12.0 * 2.0 + 44.0 * 5.0 + 12.0 * 5.0;
        const TITLE_FONT_SIZE: f32 = 16.0;
        let max_chars =
            (((viewport_width - RESERVED_WIDTH) / TITLE_FONT_SIZE).floor() as usize).clamp(3, 24);
        if title.chars().count() > max_chars {
            let mut truncated: String = title.chars().take(max_chars.saturating_sub(1)).collect();
            truncated.push('…');
            truncated
        } else {
            title
        }
    }

    /// 渲染 Android 顶栏：文档标题 + 编辑/阅读切换/撤销/重做/保存/复制排版图标按钮（菜单入口在底部工具条）。
    pub(super) fn render_mobile_top_bar(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = cx.entity();
        let viewport_width = f32::from(window.viewport_size().width.max(px(1.0)));
        let can_undo = !self.undo_history.is_empty() && !self.read_mode;
        let can_redo = !self.redo_history.is_empty() && !self.read_mode;
        // 编辑态用书本图标进入阅读模式；阅读态用眼睛图标并高亮，点按切回编辑。
        let (mode_icon, mode_label) = if self.read_mode {
            (IconName::Eye, i18n.t("mobile_exit_read_mode", &[]))
        } else {
            (IconName::BookOpen, i18n.t("mobile_enter_read_mode", &[]))
        };
        AppBar::new("android-app-bar")
            .bg(theme.title_bar)
            .title(self.mobile_document_title(i18n, viewport_width))
            .action(
                Button::new("mobile-mode-button")
                    .icon(mode_icon)
                    .aria_label(mode_label.clone())
                    .tooltip(mode_label)
                    .selected(self.read_mode)
                    .ghost()
                    .keep_soft_keyboard()
                    .on_click(mobile_action_click(editor.clone(), op_toggle_read_mode)),
            )
            .action(
                Button::new("mobile-undo-button")
                    .icon(IconName::Undo2)
                    .aria_label(i18n.t("keys_undo", &[]))
                    .tooltip(i18n.t("keys_undo", &[]))
                    .ghost()
                    .keep_soft_keyboard()
                    .disabled(!can_undo)
                    .on_click(mobile_action_click(editor.clone(), op_undo)),
            )
            .action(
                Button::new("mobile-redo-button")
                    .icon(IconName::Redo2)
                    .aria_label(i18n.t("keys_redo", &[]))
                    .tooltip(i18n.t("keys_redo", &[]))
                    .ghost()
                    .keep_soft_keyboard()
                    .disabled(!can_redo)
                    .on_click(mobile_action_click(editor.clone(), op_redo)),
            )
            .action(
                Button::new("mobile-save-button")
                    .icon(IconName::Check)
                    .aria_label(i18n.t("menu_file_save", &[]))
                    .tooltip(i18n.t("menu_file_save", &[]))
                    .ghost()
                    .keep_soft_keyboard()
                    .on_click(mobile_action_click(editor.clone(), op_save)),
            )
            .action(
                Button::new("mobile-copy-rich-button")
                    .icon(IconName::Copy)
                    .aria_label(i18n.t("menu_copy_rich", &[]))
                    .tooltip(i18n.t("menu_copy_rich", &[]))
                    .ghost()
                    .keep_soft_keyboard()
                    .on_click(mobile_action_click(
                        editor.clone(),
                        |editor, _window, cx| editor.open_mobile_copy_rich_menu(cx),
                    )),
            )
            .into_any_element()
    }

    /// 渲染 Android 底部工具条：菜单入口 + 格式/插入/段落/查找/视图图标按钮。
    ///
    /// 按钮只用图标（文字放进无障碍标签与提示），避免中文标签在窄屏占宽度；
    /// 所有按钮带 `keep_soft_keyboard()`，点按时保持输入焦点与软键盘。
    pub(super) fn render_mobile_bottom_toolbar(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = cx.entity();
        let keyboard_open = soft_keyboard_visible(window);
        let active_quick_kind = self.mobile_quick_bar.unwrap_or(MobileSheetKind::Format);
        // 阅读模式隐藏格式/插入/段落入口，只保留菜单、查找与视图，
        // 避免阅读时误触块编辑动作。
        let mut entries: Vec<(IconName, String, MobileOp, Option<MobileSheetKind>)> =
            Vec::with_capacity(5);
        if !self.read_mode {
            entries.push((
                IconName::Palette,
                i18n.t("mobile_format_title", &[]),
                op_open_format_sheet,
                Some(MobileSheetKind::Format),
            ));
            entries.push((
                IconName::Plus,
                i18n.t("context_insert", &[]),
                op_open_insert_sheet,
                Some(MobileSheetKind::Insert),
            ));
            entries.push((
                IconName::ALargeSmall,
                i18n.t("context_paragraph", &[]),
                op_open_paragraph_sheet,
                Some(MobileSheetKind::Paragraph),
            ));
        }
        entries.push((IconName::Search, i18n.t("find_label", &[]), op_find, None));
        entries.push((
            IconName::LayoutDashboard,
            i18n.t("mobile_view_title", &[]),
            op_open_view_sheet,
            Some(MobileSheetKind::View),
        ));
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
            let label = i18n.t("mobile_menu_title", &[]);
            bar = bar.child(
                Button::new("mobile-menu-button")
                    .icon(IconName::Menu)
                    .aria_label(label.clone())
                    .tooltip(label)
                    .ghost()
                    .keep_soft_keyboard()
                    .on_click(mobile_action_click(editor.clone(), op_open_menu_sheet)),
            );
        }
        bar.children(entries.into_iter().enumerate().map(
            |(index, (icon, label, op, quick_kind))| {
                let selected =
                    keyboard_open && quick_kind.is_some_and(|kind| kind == active_quick_kind);
                Button::new(("mobile-toolbar-button", index))
                    .icon(icon)
                    .aria_label(label.clone())
                    .tooltip(label)
                    .ghost()
                    .selected(selected)
                    .keep_soft_keyboard()
                    .on_click(mobile_action_click(editor.clone(), op))
                    .into_any_element()
            },
        ))
        .into_any_element()
    }

    /// 渲染软键盘展开时位于底部工具条上方的横向快捷栏（类似 WPS 的图标工具行）。
    ///
    /// 只在键盘可见且未打开底部弹层时显示；内容随底部工具条选中的分类切换，
    /// 默认展示行内格式。所有按钮都带 `keep_soft_keyboard()`，点按不会收起输入法。
    pub(super) fn render_mobile_quick_bar(
        &self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.read_mode || self.mobile_sheet.is_some() || !soft_keyboard_visible(window) {
            return None;
        }
        let kind = match self.mobile_quick_bar.unwrap_or(MobileSheetKind::Format) {
            MobileSheetKind::Menu => MobileSheetKind::Format,
            other => other,
        };
        let editor = cx.entity();
        let items = self.mobile_quick_bar_items(kind, &editor, i18n, cx);
        if items.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .id("mobile-quick-bar")
                .w_full()
                // `overflow_x_scrollbar()` 的包装器默认 `size_full()`：不给显式高度
                // 会撑满整列，把底部工具条与状态栏挤出视口。
                .h(px(48.0))
                .flex_shrink_0()
                .items_center()
                .gap(px(2.0))
                .px(px(6.0))
                .py(px(2.0))
                .bg(theme.status_bar)
                .border_t_1()
                .border_color(theme.border)
                .overflow_x_scrollbar()
                .children(items)
                .into_any_element(),
        )
    }

    /// 按分类组装快捷栏图标按钮。
    fn mobile_quick_bar_items(
        &self,
        kind: MobileSheetKind,
        editor: &Entity<Editor>,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        match kind {
            MobileSheetKind::Format => {
                let format_kind = self.focused_format_kind(cx);
                let has_focused_block = format_kind.is_some();
                let can_format = format_kind.is_some_and(|kind| !kind.is_separator());
                vec![
                    quick_bar_button(
                        0,
                        QuickGlyph::Text("B"),
                        i18n.t("keys_bold_selection", &[]),
                        false,
                        !can_format,
                        editor,
                        op_format_bold,
                    ),
                    quick_bar_button(
                        1,
                        QuickGlyph::Text("I"),
                        i18n.t("keys_italic_selection", &[]),
                        false,
                        !can_format,
                        editor,
                        op_format_italic,
                    ),
                    quick_bar_button(
                        2,
                        QuickGlyph::Text("U"),
                        i18n.t("keys_underline_selection", &[]),
                        false,
                        !can_format,
                        editor,
                        op_format_underline,
                    ),
                    quick_bar_button(
                        3,
                        QuickGlyph::Text("</>"),
                        i18n.t("keys_code_selection", &[]),
                        false,
                        !can_format,
                        editor,
                        op_format_code,
                    ),
                    quick_bar_button(
                        4,
                        QuickGlyph::Icon(IconName::ExternalLink),
                        i18n.t("keys_insert_link", &[]),
                        false,
                        !has_focused_block,
                        editor,
                        op_insert_link,
                    ),
                ]
            }
            MobileSheetKind::Insert => {
                let entries: [(QuickGlyph, String, MobileOp); 13] = [
                    (
                        QuickGlyph::Text("▣"),
                        i18n.t("insert_image", &[]),
                        op_insert_image,
                    ),
                    (
                        QuickGlyph::Icon(IconName::ExternalLink),
                        i18n.t("insert_link", &[]),
                        op_insert_link,
                    ),
                    (
                        QuickGlyph::Text("▦"),
                        i18n.t("context_table", &[]),
                        op_insert_table,
                    ),
                    (
                        QuickGlyph::Text("{ }"),
                        i18n.t("insert_code_block", &[]),
                        op_insert_code_block,
                    ),
                    (
                        QuickGlyph::Text("∑"),
                        i18n.t("insert_math", &[]),
                        op_insert_math_block,
                    ),
                    (
                        QuickGlyph::Text("◈"),
                        i18n.t("insert_mermaid", &[]),
                        op_insert_mermaid,
                    ),
                    (
                        QuickGlyph::Text("—"),
                        i18n.t("insert_separator", &[]),
                        op_insert_separator,
                    ),
                    (
                        QuickGlyph::Text("¶↑"),
                        i18n.t("insert_paragraph_above", &[]),
                        op_insert_paragraph_above,
                    ),
                    (
                        QuickGlyph::Text("¶↓"),
                        i18n.t("insert_paragraph_below", &[]),
                        op_insert_paragraph_below,
                    ),
                    (
                        QuickGlyph::Text(">"),
                        i18n.t("insert_quote", &[]),
                        op_insert_quote,
                    ),
                    (
                        QuickGlyph::Text("•"),
                        i18n.t("insert_bulleted_list", &[]),
                        op_insert_bulleted_list,
                    ),
                    (
                        QuickGlyph::Text("1."),
                        i18n.t("insert_numbered_list", &[]),
                        op_insert_numbered_list,
                    ),
                    (
                        QuickGlyph::Text("☑"),
                        i18n.t("insert_task_list", &[]),
                        op_insert_task_list,
                    ),
                ];
                entries
                    .into_iter()
                    .enumerate()
                    .map(|(index, (glyph, label, op))| {
                        quick_bar_button(index, glyph, label, false, false, editor, op)
                    })
                    .collect()
            }
            MobileSheetKind::Paragraph => {
                let block_kind = self.focused_format_kind(cx);
                let can_convert = block_kind.as_ref().is_some_and(can_convert_paragraph_kind);
                let mut items = Vec::with_capacity(7);
                for level in 1u8..=6 {
                    let selected = block_kind == Some(BlockKind::Heading { level });
                    let label = i18n.t(&format!("context_heading_{level}"), &[]);
                    let glyph = match level {
                        1 => "H1",
                        2 => "H2",
                        3 => "H3",
                        4 => "H4",
                        5 => "H5",
                        _ => "H6",
                    };
                    items.push(quick_bar_button(
                        level as usize - 1,
                        QuickGlyph::Text(glyph),
                        label,
                        selected,
                        !can_convert,
                        editor,
                        op_convert_heading(level),
                    ));
                }
                items.push(quick_bar_button(
                    6,
                    QuickGlyph::Text("¶"),
                    i18n.t("context_paragraph", &[]),
                    block_kind == Some(BlockKind::Paragraph),
                    !can_convert,
                    editor,
                    op_convert_paragraph,
                ));
                items
            }
            MobileSheetKind::View => {
                let mode_label = match self.view_mode {
                    super::ViewMode::Source => i18n.t("status_mode_rendered", &[]),
                    super::ViewMode::Rendered => i18n.t("status_mode_source", &[]),
                };
                vec![
                    quick_bar_button(
                        0,
                        QuickGlyph::Icon(IconName::Replace),
                        mode_label,
                        false,
                        false,
                        editor,
                        op_toggle_view,
                    ),
                    quick_bar_button(
                        1,
                        QuickGlyph::Icon(IconName::Search),
                        i18n.t("keys_find_in_document", &[]),
                        false,
                        false,
                        editor,
                        op_find,
                    ),
                    quick_bar_button(
                        2,
                        QuickGlyph::Icon(IconName::FolderOpen),
                        i18n.t("status_files", &[]),
                        self.workspace.is_open,
                        false,
                        editor,
                        op_toggle_workspace,
                    ),
                    quick_bar_button(
                        3,
                        QuickGlyph::Icon(IconName::PanelLeft),
                        i18n.t("status_outline", &[]),
                        self.workspace.outline_panel_open,
                        false,
                        editor,
                        op_toggle_outline,
                    ),
                ]
            }
            MobileSheetKind::Menu | MobileSheetKind::Settings => Vec::new(),
        }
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
        if kind == MobileSheetKind::Settings {
            return Some(self.mobile_settings_sheet(theme, i18n, window, cx));
        }
        let editor = cx.entity();
        let close_editor = editor.clone();
        let (title, items) = self.mobile_sheet_items(kind, &editor, theme, i18n, cx);
        let viewport_height = f32::from(window.viewport_size().height.max(px(1.0)));
        // 菜单根层只有几个分类，按内容收缩高度，避免一打开就是大半屏空白。
        let height_ratio = if kind == MobileSheetKind::Menu && self.mobile_menu_path.is_empty() {
            0.44
        } else {
            0.62
        };
        let sheet_height = (viewport_height * height_ratio).clamp(220.0, 560.0);
        let bottom_inset = bottom_safe_area(window);
        // 头部只保留必要的导航动作：菜单根层提供「退出」，子层提供「返回」。
        // 拖拽手柄、点遮罩与点条目后自动收起已覆盖关闭需求，不再放重复的「关闭」按钮。
        let mut sheet_actions: Option<AnyElement> = None;
        if kind == MobileSheetKind::Menu {
            if self.mobile_menu_path.is_empty() {
                let quit_editor = editor.clone();
                sheet_actions = Some(
                    Button::new("mobile-sheet-quit")
                        .label(i18n.t("menu_file_quit", &[]))
                        .secondary()
                        .compact()
                        .on_click(
                            move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                                quit_editor.update(cx, |editor, cx| {
                                    editor.close_mobile_sheet();
                                    cx.notify();
                                });
                                crate::app_menu::dispatch_menu_action(
                                    &crate::components::QuitApplication,
                                    cx,
                                );
                            },
                        )
                        .into_any_element(),
                );
            } else {
                let back_editor = editor.clone();
                sheet_actions = Some(
                    Button::new("mobile-sheet-back")
                        .label(i18n.t("mobile_menu_back", &[]))
                        .secondary()
                        .compact()
                        .on_click(
                            move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                                back_editor.update(cx, |editor, cx| {
                                    editor.mobile_menu_path.pop();
                                    cx.notify();
                                });
                            },
                        )
                        .into_any_element(),
                );
            }
        }
        let sheet = BottomSheet::new()
            .size(BottomSheetSize::Custom)
            .height(px(sheet_height))
            .title(title)
            .when_some(sheet_actions, |sheet, actions| sheet.actions(actions))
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
                    if editor.mobile_sheet.is_some() {
                        editor.close_mobile_sheet();
                        cx.notify();
                    }
                });
            });
        Some(sheet.into_any_element())
    }

    /// 打开移动端镜像源设置弹层（更新检查失败时可直接跳转）。
    pub(super) fn open_mobile_settings_sheet(&mut self, cx: &mut Context<Self>) {
        self.mobile_menu_path.clear();
        self.open_mobile_sheet(MobileSheetKind::Settings, cx);
    }

    /// 移动端设置弹层：GitHub 更新镜像源与镜像回退开关。
    ///
    /// 与桌面「偏好设置 → 更新」共享 `EditorSettings` 持久化：官方直连优先，
    /// 直连失败且开启回退时按用户填写顺序尝试镜像；检查失败弹窗可直接跳回这里。
    fn mobile_settings_sheet(
        &mut self,
        theme: &Theme,
        i18n: &I18nSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor = cx.entity();
        let input = if let Some(existing) = self.mobile_mirror_input.as_ref() {
            existing.clone()
        } else {
            let current = crate::config::EditorSettings::custom_mirrors(cx).join("\n");
            let created = cx.new(|cx| {
                InputState::new(window, cx)
                    .multi_line(true)
                    .submit_on_enter(false)
                    .default_value(current.as_str())
            });
            cx.observe(&created, |_, _, cx| cx.notify()).detach();
            self.mobile_mirror_input = Some(created.clone());
            created
        };
        let use_mirrors = crate::config::EditorSettings::use_mirrors(cx);
        let viewport_height = f32::from(window.viewport_size().height.max(px(1.0)));
        let sheet_height = (viewport_height * 0.72).clamp(300.0, 640.0);
        let bottom_inset = bottom_safe_area(window);

        let back_editor = editor.clone();
        let back_button = Button::new("mobile-settings-back")
            .label(i18n.t("mobile_menu_back", &[]))
            .secondary()
            .compact()
            .on_click(
                move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    back_editor.update(cx, |editor, cx| {
                        editor.mobile_menu_path.clear();
                        editor.open_mobile_sheet(MobileSheetKind::Menu, cx);
                    });
                },
            )
            .into_any_element();

        let toggle_input = input.clone();
        let toggle_editor = editor.clone();
        let toggle_button = Button::new("mobile-mirrors-toggle")
            .label(i18n.t("mobile_use_mirrors", &[]))
            .selected(use_mirrors)
            .on_click(
                move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    let next = !crate::config::EditorSettings::use_mirrors(cx);
                    save_mobile_mirrors(cx, &toggle_input, next);
                    toggle_editor.update(cx, |_, cx| cx.notify());
                },
            )
            .into_any_element();

        let save_input = input.clone();
        let save_editor = editor.clone();
        let save_button = Button::new("mobile-mirrors-save")
            .label(i18n.t("menu_file_save", &[]))
            .on_click(
                move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    let use_mirrors = crate::config::EditorSettings::use_mirrors(cx);
                    save_mobile_mirrors(cx, &save_input, use_mirrors);
                    save_editor.update(cx, |_, cx| cx.notify());
                },
            )
            .into_any_element();

        let fill_input = input.clone();
        let fill_editor = editor.clone();
        let fill_button = Button::new("mobile-mirrors-fill-default")
            .label(i18n.t("pref_update_fill_default_mirrors", &[]))
            .secondary()
            .on_click(
                move |_event: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let defaults = crate::update::recommended_mirrors().join("\n");
                    fill_input.update(cx, |state, cx| {
                        state.set_value(defaults.as_str(), window, cx);
                    });
                    let use_mirrors = crate::config::EditorSettings::use_mirrors(cx);
                    save_mobile_mirrors(cx, &fill_input, use_mirrors);
                    fill_editor.update(cx, |_, cx| cx.notify());
                },
            )
            .into_any_element();

        let check_input = input.clone();
        let check_editor = editor.clone();
        let check_button = Button::new("mobile-mirrors-check-update")
            .label(i18n.t("menu_help_check_updates", &[]))
            .secondary()
            .on_click(
                move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    let use_mirrors = crate::config::EditorSettings::use_mirrors(cx);
                    save_mobile_mirrors(cx, &check_input, use_mirrors);
                    check_editor.update(cx, |editor, cx| {
                        editor.close_mobile_sheet();
                        cx.notify();
                    });
                    crate::app_menu::dispatch_menu_action(&crate::components::CheckForUpdates, cx);
                },
            )
            .into_any_element();

        let close_editor = editor.clone();
        BottomSheet::new()
            .size(BottomSheetSize::Custom)
            .height(px(sheet_height))
            .title(i18n.t("menu_settings", &[]))
            .actions(back_button)
            .content(
                div()
                    .w_full()
                    .h_full()
                    .overflow_y_scrollbar()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .px(px(16.0))
                    .pt(px(10.0))
                    .pb(px(16.0) + bottom_inset)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(i18n.t("pref_update_use_mirrors_hint", &[])),
                    )
                    .child(toggle_button)
                    .child(
                        div()
                            .text_sm()
                            .child(i18n.t("pref_update_mirrors_label", &[])),
                    )
                    .child(div().w_full().child(TextArea::new(&input).rows(4)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(i18n.t("pref_update_mirrors_hint", &[])),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(save_button)
                            .child(fill_button)
                            .child(check_button),
                    ),
            )
            .on_close(move |_window, cx| {
                close_editor.update(cx, |editor, cx| {
                    if editor.mobile_sheet.is_some() {
                        editor.close_mobile_sheet();
                        cx.notify();
                    }
                });
            })
            .into_any_element()
    }

    /// 按弹层种类组装标题与条目。
    fn mobile_sheet_items(
        &self,
        kind: MobileSheetKind,
        editor: &Entity<Editor>,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> (String, Vec<AnyElement>) {
        let title = sheet_title(kind, i18n);
        let items = match kind {
            MobileSheetKind::Menu => {
                return self.mobile_menu_sheet_items(editor, theme, i18n, cx);
            }
            MobileSheetKind::Format => self.mobile_format_sheet_items(editor, theme, i18n, cx),
            MobileSheetKind::Insert => self.mobile_insert_sheet_items(editor, i18n),
            MobileSheetKind::Paragraph => {
                self.mobile_paragraph_sheet_items(editor, theme, i18n, cx)
            }
            MobileSheetKind::View => self.mobile_view_sheet_items(editor, theme, i18n),
            // 设置页自带输入控件，不走通用列表项渲染。
            MobileSheetKind::Settings => Vec::new(),
        };
        (title, items)
    }

    /// 应用菜单弹层：按层级下钻，只展示当前级菜单，不再一次展开全部子菜单。
    fn mobile_menu_sheet_items(
        &self,
        editor: &Entity<Editor>,
        theme: &Theme,
        i18n: &I18nSnapshot,
        cx: &mut Context<Self>,
    ) -> (String, Vec<AnyElement>) {
        let menus = mobile_menus(cx);
        let Some(level) = resolve_mobile_menu_level(&menus, &self.mobile_menu_path) else {
            return (sheet_title(MobileSheetKind::Menu, i18n), Vec::new());
        };
        let mut items = Vec::new();
        let mut row_id = 0usize;
        match level {
            MobileMenuLevel::Root(roots) => {
                for (index, menu) in roots.iter().enumerate() {
                    items.push(mobile_menu_nav_row(
                        row_id,
                        menu.name.clone(),
                        vec![index],
                        editor,
                    ));
                    row_id += 1;
                }
                // Android 没有独立偏好窗口，镜像源等更新设置放在本地弹层里。
                let settings_editor = editor.clone();
                items.push(
                    ListTile::new(("mobile-menu-item", row_id), i18n.t("menu_settings", &[]))
                        .trailing_icon(IconName::ChevronRight)
                        .on_click(
                            move |_event: &ClickEvent, _window: &mut Window, cx: &mut App| {
                                settings_editor.update(cx, |editor, cx| {
                                    editor.mobile_menu_path.clear();
                                    editor.open_mobile_sheet(MobileSheetKind::Settings, cx);
                                });
                            },
                        )
                        .into_any_element(),
                );
                (sheet_title(MobileSheetKind::Menu, i18n), items)
            }
            MobileMenuLevel::Items {
                title,
                items: entries,
            } => {
                push_mobile_menu_items(
                    &mut items,
                    entries,
                    &self.mobile_menu_path,
                    editor,
                    theme,
                    &mut row_id,
                );
                (title.to_string(), items)
            }
        }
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

#[cfg(test)]
mod tests {
    use rgpui::{AppContext as _, TestAppContext};

    use super::Editor;
    use crate::components::{
        BlockEvent, BlockKind, CloseWindow, NewDocument, NewWindow, OpenPreferences,
        QuitApplication,
    };

    /// 与 `editor::tests` 一致的测试应用初始化。
    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::i18n::init_with_language_id(cx, "en-US");
            rgpui::theme::init(cx);
            crate::components::init(cx);
            crate::app_menu::init_pending_application_quit_for_test(cx);
        });
    }

    /// 移动端菜单应显示退出与新建文档，隐藏多窗口/偏好等桌面专属动作。
    #[test]
    fn mobile_menu_keeps_quit_and_new_document_actions() {
        assert!(
            !super::is_desktop_only_menu_action(&QuitApplication),
            "Android 菜单需要退出入口"
        );
        assert!(!super::is_desktop_only_menu_action(&NewDocument));
        assert!(super::is_desktop_only_menu_action(&NewWindow));
        assert!(super::is_desktop_only_menu_action(&CloseWindow));
        assert!(super::is_desktop_only_menu_action(&OpenPreferences));
    }

    /// 菜单下钻路径只解析当前级，不一次性展开所有子菜单。
    #[test]
    fn mobile_menu_level_resolves_nested_submenus() {
        use rgpui::{OwnedMenu, OwnedMenuItem};

        let menus = vec![OwnedMenu {
            name: "File".into(),
            disabled: false,
            items: vec![OwnedMenuItem::Submenu(OwnedMenu {
                name: "Copy Rich".into(),
                disabled: false,
                items: vec![],
            })],
        }];
        assert!(
            matches!(
                super::resolve_mobile_menu_level(&menus, &[]),
                Some(super::MobileMenuLevel::Root(root)) if root.len() == 1
            ),
            "空路径应显示顶层分类"
        );
        assert!(
            matches!(
                super::resolve_mobile_menu_level(&menus, &[0]),
                Some(super::MobileMenuLevel::Items { title, items }) if title == "File" && items.len() == 1
            ),
            "一级路径应显示该分类下的菜单项"
        );
        assert!(
            matches!(
                super::resolve_mobile_menu_level(&menus, &[0, 0]),
                Some(super::MobileMenuLevel::Items { title, items }) if title == "Copy Rich" && items.is_empty()
            ),
            "二级路径应显示子菜单内容"
        );
        assert!(
            super::resolve_mobile_menu_level(&menus, &[0, 1]).is_none(),
            "越界路径应被判为失效"
        );
    }

    /// 进入阅读模式会记住编辑焦点、清空挂起焦点；切回编辑模式恢复原块焦点。
    #[rgpui::test]
    async fn read_mode_toggle_saves_and_restores_edit_focus(cx: &mut TestAppContext) {
        init(cx);
        let (editor, cx) = cx.add_window_view(|_window, cx| {
            Editor::from_markdown(cx, "# Title\n\nbody".to_string(), None)
        });
        // 首帧渲染应用初始 pending_focus，让首块真正获焦。
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let first_id =
            editor.read_with(cx, |editor, _| editor.document.root_blocks()[0].entity_id());

        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.toggle_read_mode_from_ui(window, cx);
                assert!(editor.read_mode, "应进入阅读模式");
                assert!(editor.pending_focus.is_none(), "进入阅读模式应清空挂起焦点");
                assert_eq!(editor.read_mode_restore_focus, Some(first_id));
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.toggle_read_mode_from_ui(window, cx);
                assert!(!editor.read_mode, "应切回编辑模式");
                assert_eq!(editor.pending_focus, Some(first_id), "应恢复原块焦点");
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let focused = editor.read(cx).focusable_entity_by_id(first_id).unwrap();
            assert!(
                focused.read(cx).focus_handle.is_focused(window),
                "切回编辑模式后原块应重新获焦"
            );
        });
    }

    /// 阅读模式下块事件不聚焦、不修改任务勾选状态。
    #[rgpui::test]
    async fn read_mode_ignores_edit_block_events(cx: &mut TestAppContext) {
        init(cx);
        let editor = cx.new(|cx| Editor::from_markdown(cx, "- [ ] todo".to_string(), None));
        let task = editor.read_with(cx, |editor, _| editor.document.root_blocks()[0].clone());
        assert_eq!(
            task.read_with(cx, |task, _cx| task.kind()),
            BlockKind::TaskListItem { checked: false }
        );

        editor.update(cx, |editor, cx| {
            editor.read_mode = true;
            editor.pending_focus = None;
            editor.on_block_event(task.clone(), &BlockEvent::ToggleTaskChecked, cx);
            editor.on_block_event(task.clone(), &BlockEvent::RequestFocus, cx);
            assert!(
                editor.pending_focus.is_none(),
                "阅读模式 RequestFocus 不应请求聚焦",
            );
            assert_eq!(
                task.read(cx).kind(),
                BlockKind::TaskListItem { checked: false },
                "阅读模式不应切换任务勾选",
            );
            assert!(editor.serialized_document_text(cx).contains("[ ]"));
        });
    }
}
