//! 编辑器布局与主题选择（基于 rgpui 通用主题）。
//!
//! 颜色全部直接使用 rgpui `Theme` 调色板（`theme.colors.X`
//! 经 `Deref` 可直接写作 `theme.X`）；本模块只保留组件
//! 没有对应项的布局尺寸与字排（转为常量），
//! 以及明/暗两套内置主题的选择与切换。

use std::path::Path;

use anyhow::bail;
use rgpui::{App, Font, FontFallbacks, FontWeight, Theme, ThemeMode, ThemeRegistry, font};

use crate::config::{RumarkConfigDirs, sanitize_config_stem};

/// 深色内置主题标识（兼容旧存用户配置）。
pub const THEME_ID_DARK: &str = "rumark";
/// 浅色内置主题标识（兼容旧存用户配置）。
pub const THEME_ID_LIGHT: &str = "rumark-light";

/// 可选界面主题的元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeCatalogEntry {
    /// 主题标识。
    pub id: String,
    /// 展示名称。
    pub name: String,
}

/// 返回内置主题目录（深/浅各一）。
pub fn bundled_theme_catalog() -> Vec<ThemeCatalogEntry> {
    vec![
        ThemeCatalogEntry {
            id: THEME_ID_DARK.into(),
            name: "Rumark".into(),
        },
        ThemeCatalogEntry {
            id: THEME_ID_LIGHT.into(),
            name: "Rumark Light".into(),
        },
    ]
}

/// 主题标识对应的明暗模式，未知标识回退到浅色。
pub fn theme_mode_for_id(theme_id: &str) -> ThemeMode {
    if theme_id == THEME_ID_DARK {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    }
}

/// 是否为内置主题标识（与注册表自定义主题重名时内置优先）。
fn is_builtin_theme_id(theme_id: &str) -> bool {
    theme_id == THEME_ID_DARK || theme_id == THEME_ID_LIGHT
}

/// 当前生效主题的标识：自定义主题返回注册表中的主题名。
pub fn active_theme_id(cx: &App) -> String {
    let theme = Theme::global(cx);
    let active = if theme.is_dark() {
        &theme.dark_theme
    } else {
        &theme.light_theme
    };
    if active.is_default {
        (if theme.is_dark() {
            THEME_ID_DARK
        } else {
            THEME_ID_LIGHT
        })
        .to_string()
    } else {
        active.name.to_string()
    }
}

/// 返回主题目录：内置两套 + 已导入的自定义主题（按名称排序）。
pub fn available_theme_catalog(cx: &App) -> Vec<ThemeCatalogEntry> {
    let mut catalog = bundled_theme_catalog();
    let mut custom: Vec<ThemeCatalogEntry> = ThemeRegistry::global(cx)
        .sorted_themes()
        .into_iter()
        .filter(|config| !config.is_default && !is_builtin_theme_id(config.name.as_str()))
        .map(|config| ThemeCatalogEntry {
            id: config.name.to_string(),
            name: config.name.to_string(),
        })
        .collect();
    custom.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
    catalog.extend(custom);
    catalog
}

/// 把配置中的主题安装到全局状态（先恢复已导入的主题包，再应用保存的标识）。
pub fn init(cx: &mut App, theme_id: &str) {
    rgpui::theme::init(cx);
    load_persisted_theme_configs(cx);
    set_theme_by_id(cx, theme_id);
    // 用户选择过字体族就覆盖主题默认（空串跟随系统）。
    if let Ok(preferences) = crate::config::read_app_preferences() {
        apply_font_family(cx, &preferences.font_family);
    }
}

/// 把字体族应用到全局主题；空串恢复框架默认。
pub fn apply_font_family(cx: &mut App, family: &str) {
    let family = family.trim();
    Theme::global_mut(cx).font_family = if family.is_empty() {
        ".SystemUIFont".into()
    } else {
        family.into()
    };
}

/// 按标识切换主题：内置走默认明暗主题，自定义包走注册表按名称应用；未知标识返回 `false`。
pub fn set_theme_by_id(cx: &mut App, theme_id: &str) -> bool {
    if is_builtin_theme_id(theme_id) {
        apply_builtin_theme(cx, theme_mode_for_id(theme_id));
    } else if !Theme::apply_named(theme_id, None, cx) {
        return false;
    }
    // 同步滚动条外观，与组件初始化保持一致。
    Theme::sync_scrollbar_appearance(cx);
    // Android 端把当前背景色落盘，原生启动层据此在 Rust 首帧前铺同色窗口底，
    // 避免深色主题冷启动/切后台返回时闪白。
    #[cfg(target_os = "android")]
    crate::android_paths::record_launch_theme(Theme::global(cx).background);
    true
}

/// 应用内置默认明/暗主题。
///
/// 不能直接用 `Theme::change`：`apply_named` 会把选中的主题写进
/// `theme.light_theme` / `dark_theme`，之后再 `change(Light)` 只会重放
/// 缓存里那张主题配置，导致从其它浅色主题切回 Rumark Light 不生效。
fn apply_builtin_theme(cx: &mut App, mode: ThemeMode) {
    if !cx.has_global::<Theme>() {
        rgpui::theme::init(cx);
    }
    let config = {
        let registry = ThemeRegistry::global(cx);
        match mode {
            ThemeMode::Dark => registry.default_dark_theme().clone(),
            ThemeMode::Light => registry.default_light_theme().clone(),
        }
    };
    let theme = Theme::global_mut(cx);
    theme.mode = mode;
    theme.apply_config(&config);
}

/// 从配置目录恢复已导入的主题包（坏包跳过，与语言包行为一致）。
fn load_persisted_theme_configs(cx: &mut App) {
    let Ok(dirs) = RumarkConfigDirs::from_system() else {
        return;
    };
    load_persisted_theme_configs_from_dirs(cx, &dirs);
}

/// 用指定目录集恢复已导入的主题包。
fn load_persisted_theme_configs_from_dirs(cx: &mut App, dirs: &RumarkConfigDirs) {
    let themes_dir = dirs.themes_dir();
    if !themes_dir.exists() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&themes_dir) else {
        return;
    };
    let mut files: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    for path in files {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let _ = ThemeRegistry::global_mut(cx).load_themes_from_str(&content);
    }
}

/// 导入用户主题包：落盘规范化副本并注册，返回包内主题名。
pub fn load_theme_config(cx: &mut App, path: impl AsRef<Path>) -> anyhow::Result<Vec<String>> {
    let dirs = RumarkConfigDirs::from_system()?;
    import_theme_config_with_dirs(cx, path, &dirs)
}

/// 用指定目录集导入用户主题包。
fn import_theme_config_with_dirs(
    cx: &mut App,
    path: impl AsRef<Path>,
    dirs: &RumarkConfigDirs,
) -> anyhow::Result<Vec<String>> {
    let content = std::fs::read_to_string(path.as_ref())?;
    let theme_set: rgpui::ThemeSet = serde_json::from_str(&content)?;
    if theme_set.themes.is_empty() {
        bail!(
            "theme pack '{}' contains no themes",
            path.as_ref().display()
        );
    }
    ThemeRegistry::global_mut(cx).load_themes_from_str(&content)?;
    let stem = if theme_set.name.is_empty() {
        theme_set.themes[0].name.to_string()
    } else {
        theme_set.name.to_string()
    };
    let file_name = format!("{}.json", sanitize_config_stem(&stem));
    let themes_dir = dirs.themes_dir();
    crate::atomic_file::write_text(&themes_dir.join(file_name), &content)?;
    Ok(theme_set
        .themes
        .iter()
        .map(|theme| theme.name.to_string())
        .collect())
}

// 以下布局/字排取自旧内置主题默认值（深浅两套共用），转为常量。

/// 编辑器布局尺寸常量。
#[derive(Debug, Clone)]
pub struct ThemeDimensions {
    /// 布局尺寸 `editor_padding`。
    pub editor_padding: f32,
    /// 布局尺寸 `block_gap`。
    pub block_gap: f32,
    /// 布局尺寸 `block_min_height`。
    pub block_min_height: f32,
    /// 布局尺寸 `block_padding_y`。
    pub block_padding_y: f32,
    /// 布局尺寸 `block_padding_x`。
    pub block_padding_x: f32,
    /// 布局尺寸 `nested_block_indent`。
    pub nested_block_indent: f32,
    /// 布局尺寸 `list_marker_gap`。
    pub list_marker_gap: f32,
    /// 布局尺寸 `list_marker_width`。
    pub list_marker_width: f32,
    /// 布局尺寸 `ordered_list_marker_width`。
    pub ordered_list_marker_width: f32,
    /// 布局尺寸 `task_checkbox_size`。
    pub task_checkbox_size: f32,
    /// 布局尺寸 `task_checkbox_radius`。
    pub task_checkbox_radius: f32,
    /// 布局尺寸 `task_checkbox_border_width`。
    pub task_checkbox_border_width: f32,
    /// 布局尺寸 `task_checkbox_check_size`。
    pub task_checkbox_check_size: f32,
    /// 布局尺寸 `h1_padding_bottom`。
    pub h1_padding_bottom: f32,
    /// 布局尺寸 `h1_margin_bottom`。
    pub h1_margin_bottom: f32,
    /// 布局尺寸 `cursor_width`。
    pub cursor_width: f32,
    /// 布局尺寸 `underline_thickness`。
    pub underline_thickness: f32,
    /// 布局尺寸 `h1_border_width`（h1/h2 标题下边框，对齐 Typora/GitHub 样式）。
    pub h1_border_width: f32,
    /// 布局尺寸 `quote_border_width`。
    pub quote_border_width: f32,
    /// 布局尺寸 `quote_padding_left`。
    pub quote_padding_left: f32,
    /// 布局尺寸 `callout_padding_x`。
    pub callout_padding_x: f32,
    /// 布局尺寸 `callout_padding_y`。
    pub callout_padding_y: f32,
    /// 布局尺寸 `callout_body_gap`。
    pub callout_body_gap: f32,
    /// 布局尺寸 `callout_radius`。
    pub callout_radius: f32,
    /// 布局尺寸 `callout_border_width`。
    pub callout_border_width: f32,
    /// 布局尺寸 `callout_header_gap`。
    pub callout_header_gap: f32,
    /// 布局尺寸 `callout_header_margin_bottom`。
    pub callout_header_margin_bottom: f32,
    /// 布局尺寸 `footnote_padding_x`。
    pub footnote_padding_x: f32,
    /// 布局尺寸 `footnote_padding_y`。
    pub footnote_padding_y: f32,
    /// 布局尺寸 `footnote_radius`。
    pub footnote_radius: f32,
    /// 布局尺寸 `footnote_badge_padding_x`。
    pub footnote_badge_padding_x: f32,
    /// 布局尺寸 `footnote_badge_padding_y`。
    pub footnote_badge_padding_y: f32,
    /// 布局尺寸 `separator_thickness`。
    pub separator_thickness: f32,
    /// 布局尺寸 `separator_inset_x`。
    pub separator_inset_x: f32,
    /// 布局尺寸 `separator_margin_y`。
    pub separator_margin_y: f32,
    /// 布局尺寸 `code_block_padding_y`。
    pub code_block_padding_y: f32,
    /// 布局尺寸 `code_block_padding_x`。
    pub code_block_padding_x: f32,
    /// 布局尺寸 `code_bg_pad_x`。
    pub code_bg_pad_x: f32,
    /// 布局尺寸 `code_bg_pad_y`。
    pub code_bg_pad_y: f32,
    /// 布局尺寸 `code_bg_radius`。
    pub code_bg_radius: f32,
    /// 布局尺寸 `code_language_input_width`。
    pub code_language_input_width: f32,
    /// 布局尺寸 `code_language_input_height`。
    pub code_language_input_height: f32,
    /// 布局尺寸 `code_language_input_padding_x`。
    pub code_language_input_padding_x: f32,
    /// 布局尺寸 `code_language_input_padding_y`。
    pub code_language_input_padding_y: f32,
    /// 布局尺寸 `code_language_input_radius`。
    pub code_language_input_radius: f32,
    /// 布局尺寸 `code_language_input_border_width`。
    pub code_language_input_border_width: f32,
    /// 布局尺寸 `code_language_input_gap`。
    pub code_language_input_gap: f32,
    /// 布局尺寸 `table_cell_padding_x`。
    pub table_cell_padding_x: f32,
    /// 布局尺寸 `table_cell_padding_y`。
    pub table_cell_padding_y: f32,
    /// 布局尺寸 `table_cell_min_height`。
    pub table_cell_min_height: f32,
    /// 布局尺寸 `table_append_button_extent`。
    pub table_append_button_extent: f32,
    /// 布局尺寸 `table_append_button_inset`。
    pub table_append_button_inset: f32,
    /// 布局尺寸 `table_append_activation_band`。
    pub table_append_activation_band: f32,
    /// 布局尺寸 `image_radius`。
    pub image_radius: f32,
    /// 布局尺寸 `image_root_max_height`。
    pub image_root_max_height: f32,
    /// 布局尺寸 `image_cell_max_height`。
    pub image_cell_max_height: f32,
    /// 布局尺寸 `image_root_placeholder_height`。
    pub image_root_placeholder_height: f32,
    /// 布局尺寸 `image_cell_placeholder_height`。
    pub image_cell_placeholder_height: f32,
    /// 布局尺寸 `image_caption_gap`。
    pub image_caption_gap: f32,
    /// 布局尺寸 `badge_image_max_height`：徽章行图片（shields.io / Actions 徽章）的显示高度上限。
    pub badge_image_max_height: f32,
    /// 布局尺寸 `badge_image_placeholder_width`：徽章图片加载中/失败占位框的宽度。
    pub badge_image_placeholder_width: f32,
    /// 布局尺寸 `scrollbar_width`。
    pub scrollbar_width: f32,
    /// 布局尺寸 `scrollbar_right`。
    pub scrollbar_right: f32,
    /// 布局尺寸 `centered_shrink_start`。
    pub centered_shrink_start: f32,
    /// 布局尺寸 `centered_shrink_end`。
    pub centered_shrink_end: f32,
    /// 布局尺寸 `centered_min_ratio`。
    pub centered_min_ratio: f32,
    /// 布局尺寸 `dialog_width`。
    pub dialog_width: f32,
    /// 布局尺寸 `dialog_padding`。
    pub dialog_padding: f32,
    /// 布局尺寸 `dialog_gap`。
    pub dialog_gap: f32,
    /// 布局尺寸 `dialog_radius`。
    pub dialog_radius: f32,
    /// 布局尺寸 `dialog_border_width`。
    pub dialog_border_width: f32,
    /// 布局尺寸 `dialog_button_gap`。
    pub dialog_button_gap: f32,
    /// 布局尺寸 `menu_bar_gap`。
    #[cfg_attr(any(target_os = "android", feature = "tui"), allow(dead_code))]
    pub menu_bar_gap: f32,
    /// 标题栏开头品牌文字大小（目标：比窗内菜单大一档、加粗突出）。
    pub titlebar_brand_text_size: f32,
    /// 标题栏品牌图标边长（收紧 viewBox 后字形已铺满，18px 与菜单文字视觉平衡）。
    #[cfg_attr(feature = "tui", allow(dead_code))]
    pub titlebar_brand_icon_size: f32,
    /// 标题栏窗内菜单按钮文字大小（目标：比品牌小，比旧默认按钮小）。
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub titlebar_menu_text_size: f32,
    /// 布局尺寸 `menu_item_radius`。
    pub menu_item_radius: f32,
    /// 布局尺寸 `table_insert_dialog_width`。
    pub table_insert_dialog_width: f32,
    /// 布局尺寸 `table_insert_stepper_gap`。
    pub table_insert_stepper_gap: f32,
    /// 布局尺寸 `table_insert_stepper_button_size`。
    pub table_insert_stepper_button_size: f32,
    /// 布局尺寸 `table_insert_stepper_value_min_width`。
    pub table_insert_stepper_value_min_width: f32,
    /// 布局尺寸 `table_insert_stepper_value_padding_x`。
    pub table_insert_stepper_value_padding_x: f32,
    /// 布局尺寸 `table_insert_stepper_radius`。
    pub table_insert_stepper_radius: f32,
}

impl ThemeDimensions {
    /// 默认布局尺寸。
    pub const DEFAULT: Self = Self {
        // 终端单元格较少，纯 TUI 尽量把正文空间留给文档。
        editor_padding: if cfg!(feature = "tui") { 0.0 } else { 24.0 },
        block_gap: if cfg!(feature = "tui") { 0.0 } else { 6.0 },
        block_min_height: if cfg!(feature = "tui") { 20.0 } else { 28.0 },
        block_padding_y: if cfg!(feature = "tui") { 0.0 } else { 4.0 },
        block_padding_x: if cfg!(feature = "tui") { 2.0 } else { 12.0 },
        nested_block_indent: if cfg!(feature = "tui") { 8.0 } else { 20.0 },
        list_marker_gap: if cfg!(feature = "tui") { 4.0 } else { 8.0 },
        list_marker_width: if cfg!(feature = "tui") { 8.0 } else { 12.0 },
        ordered_list_marker_width: if cfg!(feature = "tui") { 14.0 } else { 20.0 },
        task_checkbox_size: 14.0,
        task_checkbox_radius: 4.0,
        task_checkbox_border_width: 1.0,
        task_checkbox_check_size: 10.0,
        h1_padding_bottom: if cfg!(feature = "tui") { 0.0 } else { 4.0 },
        h1_margin_bottom: if cfg!(feature = "tui") { 0.0 } else { 4.0 },
        cursor_width: if cfg!(feature = "tui") { 0.75 } else { 2.0 },
        underline_thickness: 1.0,
        h1_border_width: if cfg!(feature = "tui") { 0.0 } else { 1.0 },
        quote_border_width: 3.0,
        quote_padding_left: 12.0,
        callout_padding_x: 14.0,
        callout_padding_y: if cfg!(feature = "tui") { 0.0 } else { 10.0 },
        callout_body_gap: if cfg!(feature = "tui") { 0.0 } else { 8.0 },
        callout_radius: 10.0,
        callout_border_width: 4.0,
        callout_header_gap: if cfg!(feature = "tui") { 0.0 } else { 6.0 },
        callout_header_margin_bottom: if cfg!(feature = "tui") { 0.0 } else { 6.0 },
        footnote_padding_x: 10.0,
        footnote_padding_y: if cfg!(feature = "tui") { 0.0 } else { 6.0 },
        footnote_radius: 6.0,
        footnote_badge_padding_x: 4.0,
        footnote_badge_padding_y: if cfg!(feature = "tui") { 0.0 } else { 1.0 },
        separator_thickness: 1.0,
        separator_inset_x: 40.0,
        separator_margin_y: if cfg!(feature = "tui") { 0.0 } else { 10.0 },
        code_block_padding_y: if cfg!(feature = "tui") { 0.0 } else { 8.0 },
        code_block_padding_x: if cfg!(feature = "tui") { 4.0 } else { 12.0 },
        code_bg_pad_x: 3.0,
        code_bg_pad_y: 1.0,
        code_bg_radius: 4.0,
        code_language_input_width: 156.0,
        code_language_input_height: if cfg!(feature = "tui") { 20.0 } else { 18.0 },
        code_language_input_padding_x: 8.0,
        // TUI：语言输入条总高固定为一个字符格（20 + 0 + 0），聚焦时不挤偏网格。
        code_language_input_padding_y: if cfg!(feature = "tui") { 0.0 } else { 3.0 },
        code_language_input_radius: 6.0,
        code_language_input_border_width: if cfg!(feature = "tui") { 0.0 } else { 1.0 },
        code_language_input_gap: if cfg!(feature = "tui") { 0.0 } else { 8.0 },
        table_cell_padding_x: 10.0,
        table_cell_padding_y: if cfg!(feature = "tui") { 0.0 } else { 8.0 },
        table_cell_min_height: if cfg!(feature = "tui") { 60.0 } else { 42.0 },
        table_append_button_extent: if cfg!(feature = "tui") { 20.0 } else { 16.0 },
        table_append_button_inset: if cfg!(feature = "tui") { 0.0 } else { 8.0 },
        table_append_activation_band: if cfg!(feature = "tui") { 0.0 } else { 18.0 },
        image_radius: 12.0,
        image_root_max_height: 420.0,
        image_cell_max_height: 180.0,
        image_root_placeholder_height: 260.0,
        image_cell_placeholder_height: 120.0,
        image_caption_gap: 8.0,
        badge_image_max_height: 20.0,
        badge_image_placeholder_width: 84.0,
        scrollbar_width: 6.0,
        scrollbar_right: 6.0,
        centered_shrink_start: 1100.0,
        centered_shrink_end: 2200.0,
        centered_min_ratio: 0.58,
        dialog_width: 460.0,
        dialog_padding: 20.0,
        dialog_gap: 14.0,
        dialog_radius: 14.0,
        dialog_border_width: 1.0,
        dialog_button_gap: 10.0,
        menu_bar_gap: 4.0,
        titlebar_brand_text_size: 14.0,
        titlebar_brand_icon_size: 18.0,
        titlebar_menu_text_size: 13.0,
        menu_item_radius: 5.0,
        table_insert_dialog_width: 380.0,
        table_insert_stepper_gap: 8.0,
        table_insert_stepper_button_size: 32.0,
        table_insert_stepper_value_min_width: 56.0,
        table_insert_stepper_value_padding_x: 10.0,
        table_insert_stepper_radius: 8.0,
    };
}

/// 编辑器字排常量（字重直接用组件 `FontWeight`）。
#[derive(Debug, Clone)]
pub struct ThemeTypography {
    /// 字排 `text_size`。
    pub text_size: f32,
    /// 字排 `text_line_height`。
    pub text_line_height: f32,
    /// 字排 `h1_size`。
    pub h1_size: f32,
    /// 字重 `h1_weight`。
    pub h1_weight: FontWeight,
    /// 字排 `h2_size`。
    pub h2_size: f32,
    /// 字重 `h2_weight`。
    pub h2_weight: FontWeight,
    /// 字排 `h3_size`。
    pub h3_size: f32,
    /// 字重 `h3_weight`。
    pub h3_weight: FontWeight,
    /// 字排 `h4_size`。
    pub h4_size: f32,
    /// 字重 `h4_weight`。
    pub h4_weight: FontWeight,
    /// 字排 `h5_size`。
    pub h5_size: f32,
    /// 字重 `h5_weight`。
    pub h5_weight: FontWeight,
    /// 字排 `h6_size`。
    pub h6_size: f32,
    /// 字重 `h6_weight`。
    pub h6_weight: FontWeight,
    /// 字排 `code_size`。
    pub code_size: f32,
    /// 字排 `dialog_body_size`。
    pub dialog_body_size: f32,
    /// 字重 `dialog_body_weight`。
    pub dialog_body_weight: FontWeight,
    /// 字排 `dialog_button_size`。
    pub dialog_button_size: f32,
    /// 字重 `dialog_button_weight`。
    pub dialog_button_weight: FontWeight,
}

impl ThemeTypography {
    /// 默认字排。
    pub const DEFAULT: Self = Self {
        text_size: if cfg!(feature = "tui") { 15.0 } else { 17.0 },
        // TUI 字符网格模式下每行占一个字符格：默认 20px 高 / 16px rem = 1.25。
        text_line_height: if cfg!(feature = "tui") { 1.25 } else { 1.6 },
        h1_size: if cfg!(feature = "tui") { 20.0 } else { 32.0 },
        h1_weight: FontWeight::BOLD,
        h2_size: if cfg!(feature = "tui") { 19.0 } else { 24.0 },
        h2_weight: FontWeight::BOLD,
        h3_size: if cfg!(feature = "tui") { 17.0 } else { 20.0 },
        h3_weight: FontWeight::SEMIBOLD,
        h4_size: if cfg!(feature = "tui") { 16.0 } else { 18.0 },
        h4_weight: FontWeight::SEMIBOLD,
        h5_size: 16.0,
        h5_weight: FontWeight::SEMIBOLD,
        h6_size: 14.0,
        h6_weight: FontWeight::SEMIBOLD,
        code_size: if cfg!(feature = "tui") { 14.0 } else { 15.0 },
        dialog_body_size: 14.0,
        dialog_body_weight: FontWeight::NORMAL,
        dialog_button_size: 14.0,
        dialog_button_weight: FontWeight::MEDIUM,
    };
}

/// 当前生效的字排：默认字排叠加用户的行距与字号偏好。
///
/// 渲染路径统一读取这里的字排，偏好窗口拖动滑块后实时生效。
/// 字号按正文字号相对默认字号的比值同比例缩放正文、各级标题与代码字号，
/// 对话框等界面字号不受影响。
pub fn active_typography() -> ThemeTypography {
    let mut typography = ThemeTypography::DEFAULT.clone();
    typography.text_line_height = if cfg!(feature = "tui") {
        tui_line_height_rem()
    } else {
        crate::editor_layout::line_height()
    };
    let scale = if cfg!(feature = "tui") {
        1.0
    } else {
        crate::editor_layout::font_size() / ThemeTypography::DEFAULT.text_size
    };
    if (scale - 1.0).abs() > f32::EPSILON {
        typography.text_size *= scale;
        typography.h1_size *= scale;
        typography.h2_size *= scale;
        typography.h3_size *= scale;
        typography.h4_size *= scale;
        typography.h5_size *= scale;
        typography.h6_size *= scale;
        typography.code_size *= scale;
    }
    typography
}

/// TUI 终端字符格物理尺寸 `(宽, 高)`，单位为像素。
///
/// TUI 下逻辑像素 = 物理像素，字符层以字符格为最小绘制单位；非 TUI 构建
/// 返回占位值，调用方只会在 `cfg(feature = "tui")` 分支读取。
pub fn tui_cell_size() -> (f32, f32) {
    #[cfg(feature = "tui")]
    {
        let (w, h) = rgpui_platform::tui::cell_pixels();
        (w.max(1) as f32, h.max(1) as f32)
    }
    #[cfg(not(feature = "tui"))]
    {
        (10.0, 20.0)
    }
}

/// TUI 当前是否处于像素输出模式（Kitty / Hybrid / iTerm2 / Sixel / Ansi）。
///
/// `RenderMode::Text` 只反查字形精灵，位图与 SVG 不会出帧；渲染层据此决定
/// 是走真实 `img()` 还是占位文本 / Mermaid 源码降级。非 TUI 构建恒为 true。
#[cfg(feature = "tui")]
pub(crate) fn tui_pixel_output_enabled() -> bool {
    !matches!(
        rgpui_platform::detected_render_mode(),
        rgpui_platform::RenderMode::Text
    )
}

#[cfg(not(feature = "tui"))]
#[allow(dead_code)]
pub(crate) fn tui_pixel_output_enabled() -> bool {
    true
}

/// TUI 网格模式正文行高（像素）：恰好等于一个字符格高度。
pub fn tui_line_height_px() -> rgpui::Pixels {
    rgpui::px(tui_cell_size().1)
}

/// TUI 网格模式行高换算成 `rems()` 倍率（窗口默认 rem = 16px）。
fn tui_line_height_rem() -> f32 {
    tui_cell_size().1 / 16.0
}

/// 当前生效的正文行距倍数。
pub fn text_line_height() -> f32 {
    if cfg!(feature = "tui") {
        tui_line_height_rem()
    } else {
        crate::editor_layout::line_height()
    }
}

/// 代码字体：等宽主字体 + 其他等宽与中日韩回退。
///
/// 编辑器整体沿用系统 UI 字体，只有代码块与行内代码切到等宽。
/// 回退表按平台一次性构建，热路径只克隆引用计数。
pub fn code_text_font() -> Font {
    static CODE_FONT: std::sync::OnceLock<Font> = std::sync::OnceLock::new();
    CODE_FONT
        .get_or_init(|| {
            let (family, fallbacks) = match std::env::consts::OS {
                "windows" => (
                    "Consolas",
                    &["Cascadia Mono", "Courier New", "Microsoft YaHei"][..],
                ),
                "macos" => ("Menlo", &["SF Mono", "Monaco", "PingFang SC"][..]),
                _ => (
                    "DejaVu Sans Mono",
                    &[
                        "Liberation Mono",
                        "Noto Sans Mono",
                        "Noto Sans CJK SC",
                        "WenQuanYi Micro Hei",
                    ][..],
                ),
            };
            let mut font = font(family);
            font.fallbacks = Some(FontFallbacks::from_fonts(
                fallbacks
                    .iter()
                    .map(|family| (*family).to_string())
                    .collect(),
            ));
            font
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用主题包（与 `ThemeSet` 同形）。
    const PACK_JSON: &str = r#"{"name":"pack","themes":[
        {"name":"Pack Dark","mode":"dark"},
        {"name":"Pack Light","mode":"light"}
    ]}"#;

    #[test]
    fn theme_ids_map_to_expected_modes() {
        assert_eq!(theme_mode_for_id(THEME_ID_DARK), ThemeMode::Dark);
        assert_eq!(theme_mode_for_id(THEME_ID_LIGHT), ThemeMode::Light);
        assert_eq!(theme_mode_for_id("unknown"), ThemeMode::Light);
    }

    #[test]
    fn builtin_catalog_lists_both_themes() {
        let catalog = bundled_theme_catalog();
        assert_eq!(catalog.len(), 2);
        let ids = catalog
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>();
        assert!(
            catalog.iter().any(|entry| entry.id == THEME_ID_DARK),
            "dark theme missing; ids: {ids:?}"
        );
        assert!(
            catalog.iter().any(|entry| entry.id == THEME_ID_LIGHT),
            "light theme missing; ids: {ids:?}"
        );
    }

    /// 框架内置主题（bundled-themes）已进入目录，且可按名称切换。
    #[rgpui::test]
    fn bundled_framework_themes_are_selectable(cx: &mut rgpui::TestAppContext) {
        cx.update(|cx| {
            init(cx, THEME_ID_LIGHT);
            let catalog = available_theme_catalog(cx);
            assert!(
                catalog.iter().any(|entry| entry.name == "Tokyo Night"),
                "bundled framework theme missing from catalog"
            );
            assert!(set_theme_by_id(cx, "Tokyo Night"));
            assert_eq!(active_theme_id(cx), "Tokyo Night");
        });
    }

    /// 内置标识切换明暗并回写标识；未知标识返回 false。
    #[rgpui::test]
    fn builtin_theme_round_trip(cx: &mut rgpui::TestAppContext) {
        cx.update(|cx| {
            init(cx, THEME_ID_LIGHT);
            assert_eq!(active_theme_id(cx), THEME_ID_LIGHT);
            assert!(set_theme_by_id(cx, THEME_ID_DARK));
            assert_eq!(active_theme_id(cx), THEME_ID_DARK);
            assert!(!set_theme_by_id(cx, "unknown"));
        });
    }

    /// 从其它浅色主题切回内置 Rumark Light 必须真正恢复默认配色，而不是重放缓存主题。
    #[rgpui::test]
    fn switching_back_to_builtin_restores_default_theme(cx: &mut rgpui::TestAppContext) {
        cx.update(|cx| {
            init(cx, THEME_ID_DARK);
            assert!(set_theme_by_id(cx, "Catppuccin Latte"));
            assert_eq!(active_theme_id(cx), "Catppuccin Latte");
            assert!(set_theme_by_id(cx, THEME_ID_LIGHT));
            assert_eq!(active_theme_id(cx), THEME_ID_LIGHT);
            assert!(Theme::global(cx).light_theme.is_default);

            // 再切回内置深色同样要恢复默认配置，而不是停留在上次的深色主题。
            assert!(set_theme_by_id(cx, "Tokyo Night"));
            assert!(set_theme_by_id(cx, THEME_ID_DARK));
            assert_eq!(active_theme_id(cx), THEME_ID_DARK);
            assert!(Theme::global(cx).dark_theme.is_default);
        });
    }

    /// 导入主题包 → 按名称应用 → 当前标识透出自定义名 → 目录恢复后仍可用。
    #[rgpui::test]
    fn custom_theme_pack_round_trip(cx: &mut rgpui::TestAppContext) {
        let root = std::env::temp_dir().join(format!(
            "rumark-theme-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock should advance")
                .as_nanos()
        ));
        let dirs = crate::config::RumarkConfigDirs::from_root(&root);
        let pack_path = root.join("pack.json");
        std::fs::create_dir_all(&root).expect("temp dir should be creatable");
        std::fs::write(&pack_path, PACK_JSON).expect("fixture should be writable");

        cx.update(|cx| {
            init(cx, THEME_ID_LIGHT);
            let names = import_theme_config_with_dirs(cx, &pack_path, &dirs)
                .expect("fixture pack should import");
            assert_eq!(names, vec!["Pack Dark", "Pack Light"]);

            assert!(set_theme_by_id(cx, "Pack Dark"));
            assert_eq!(active_theme_id(cx), "Pack Dark");

            // 目录恢复：模拟重启后注册表重建。
            load_persisted_theme_configs_from_dirs(cx, &dirs);
            assert!(set_theme_by_id(cx, "Pack Light"));
            assert_eq!(active_theme_id(cx), "Pack Light");

            // 目录包含内置两套 + 框架内置主题 + 导入两套；框架主题数量随上游版本变化，
            // 只校验这些关键项都在，避免断言被上游新增主题绑架。
            let catalog = available_theme_catalog(cx);
            assert!(catalog.iter().any(|entry| entry.id == THEME_ID_DARK));
            assert!(catalog.iter().any(|entry| entry.id == THEME_ID_LIGHT));
            assert!(catalog.iter().any(|entry| entry.id == "Pack Dark"));
            assert!(catalog.iter().any(|entry| entry.id == "Pack Light"));
        });

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn active_typography_scales_body_and_heading_sizes_with_font_size() {
        let previous = crate::editor_layout::current();
        crate::editor_layout::set_current(crate::editor_layout::EditorLayoutPreferences {
            font_size: 17.0,
            ..previous
        });
        let base = active_typography();
        assert!((base.text_size - ThemeTypography::DEFAULT.text_size).abs() < 1e-4);
        assert!((base.h1_size - ThemeTypography::DEFAULT.h1_size).abs() < 1e-4);

        crate::editor_layout::set_current(crate::editor_layout::EditorLayoutPreferences {
            font_size: 20.0,
            ..previous
        });
        let scaled = active_typography();
        let expected = 20.0 / ThemeTypography::DEFAULT.text_size;
        assert!((scaled.text_size - 20.0).abs() < 1e-4);
        assert!((scaled.h1_size - ThemeTypography::DEFAULT.h1_size * expected).abs() < 1e-4);
        assert!((scaled.code_size - ThemeTypography::DEFAULT.code_size * expected).abs() < 1e-4);
        // 对话框等界面字号不随正文字号缩放。
        assert!((scaled.dialog_body_size - ThemeTypography::DEFAULT.dialog_body_size).abs() < 1e-4);
        crate::editor_layout::set_current(previous);
    }
}
