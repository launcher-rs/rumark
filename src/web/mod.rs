//! Rumark Web：浏览器原生 DOM 承载的所见即所得 Markdown 编辑器。
//!
//! 这一版不再把 Markdown 记号和预览拆成两块：正文就是渲染后的 DOM，用户直接修改
//! 标题、列表、引用和行内样式，Rust 侧维护 DOM 与 Markdown 的双向映射。

mod dom;
mod find;
mod markdown;

use std::cell::RefCell;
#[cfg(feature = "export-epub")]
use std::collections::HashMap;
use std::rc::Rc;

use wasm_bindgen::{JsCast, closure::Closure, prelude::*};
use web_sys::{
    Document, DragEvent, Element, Event, EventTarget, HtmlElement, HtmlInputElement,
    HtmlSelectElement, HtmlTextAreaElement, KeyboardEvent, MouseEvent, Node, Range,
};

use crate::editor_layout::EditorLayoutPreferences;
use crate::i18n::I18nManager;
use serde::{Deserialize, Serialize};

use crate::web_editor::dom::{
    CARET_PAD, append, attr, caret_offset, closest_block, document, element, event_element,
    selected_range, set_attr, set_caret, strip_caret_pad, text,
};

// 保存事件闭包并保活应用，避免 wasm-bindgen 回调被回收。
thread_local! {
    static APP: RefCell<Option<Rc<RefCell<WebApp>>>> = const { RefCell::new(None) };
}

const LEGACY_DRAFT_KEY: &str = "rumark-web-draft";
const SESSION_KEY: &str = "rumark-web-session";
const THEME_KEY: &str = "rumark-web-theme";
const DRAFTS_KEY: &str = "rumark-web-drafts";
const FOCUS_KEY: &str = "rumark-web-focus";
const TYPEWRITER_KEY: &str = "rumark-web-typewriter";
const CONTENT_WIDTH_SCALE_KEY: &str = "rumark-web-content-width-scale";
const LINE_HEIGHT_KEY: &str = "rumark-web-line-height";
const FONT_SIZE_KEY: &str = "rumark-web-font-size";
const PRINT_PAGE_KEY: &str = "rumark-web-print-page";
const PAGE_VIEW_KEY: &str = "rumark-web-page-view";
const SPELLCHECK_KEY: &str = "rumark-web-spellcheck";
/// CSS 像素与毫米换算（96dpi）。
const PX_PER_MM: f32 = 96.0 / 25.4;

/// Web 打印页面设置：纸张、方向与页边距（毫米），保存在浏览器本地。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PrintPageSettings {
    paper: String,
    landscape: bool,
    margin_mm: u32,
}

impl Default for PrintPageSettings {
    fn default() -> Self {
        Self {
            paper: "a4".to_string(),
            landscape: false,
            margin_mm: 0,
        }
    }
}

impl PrintPageSettings {
    /// 读取本地保存的设置，非法值回退默认。
    fn load() -> Self {
        let value = web_sys::window()
            .and_then(|window| window.local_storage().ok())
            .flatten()
            .and_then(|storage| storage.get_item(PRINT_PAGE_KEY).ok().flatten());
        let Some(value) = value else {
            return Self::default();
        };
        let mut parts = value.split('|');
        let paper = match parts.next().unwrap_or("a4") {
            "a5" => "a5",
            "letter" => "letter",
            _ => "a4",
        }
        .to_string();
        let landscape = parts.next() == Some("landscape");
        let margin_mm = parts
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            .unwrap_or(0)
            .min(30);
        Self {
            paper,
            landscape,
            margin_mm,
        }
    }

    fn save(&self) {
        if let Some(Some(storage)) =
            web_sys::window().and_then(|window| window.local_storage().ok())
        {
            let orientation = if self.landscape {
                "landscape"
            } else {
                "portrait"
            };
            let _ = storage.set_item(
                PRINT_PAGE_KEY,
                &format!("{}|{orientation}|{}", self.paper, self.margin_mm),
            );
        }
    }

    /// 纸张尺寸（毫米，宽 × 高），横向时交换。
    fn paper_size_mm(&self) -> (f32, f32) {
        let (width, height) = match self.paper.as_str() {
            "a5" => (148.0, 210.0),
            "letter" => (215.9, 279.4),
            _ => (210.0, 297.0),
        };
        if self.landscape {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// 把纸张尺寸与页边距写到根元素 CSS 变量，供「纸张视图」排版。
    ///
    /// 写作视图的边距至少保留 8mm：打印边距允许为 0，但正文贴纸边无法输入。
    fn apply_sheet_variables(&self, root: &HtmlElement) {
        let (width_mm, height_mm) = self.paper_size_mm();
        let margin_mm = if self.margin_mm == 0 {
            16.0
        } else {
            self.margin_mm as f32
        }
        .max(8.0);
        let style = root.style();
        let _ = style.set_property("--page-width", &format!("{:.1}px", width_mm * PX_PER_MM));
        let _ = style.set_property("--page-height", &format!("{:.1}px", height_mm * PX_PER_MM));
        let _ = style.set_property("--page-margin", &format!("{margin_mm}mm"));
    }

    /// 生成打印专用样式：页面尺寸 / 方向与边距。
    ///
    /// 边距为 0 时改用正文容器内边距，既保留视觉留白，又不给浏览器页眉页脚留位置。
    fn css(&self) -> String {
        let orientation = if self.landscape {
            "landscape"
        } else {
            "portrait"
        };
        let padding = if self.margin_mm == 0 {
            "16mm 14mm"
        } else {
            "0"
        };
        format!(
            "@media print {{\n  @page {{ size: {} {}; margin: {}mm; }}\n  #print-doc {{ padding: {padding} !important; }}\n}}\n",
            self.paper, orientation, self.margin_mm
        )
    }
}

const SAMPLE_MD: &str = r#"# Rumark Web

这是一份可以直接编辑的 Markdown 文档。标题、列表和强调样式都**所见即所得**，不再显示 `#`、`**` 这类记号。

## 快速上手

- 在空段落输入 `# ` 会变成一级标题，`## ` 变成二级
- 输入 `- ` 创建列表，`1. ` 创建有序列表，`- [ ] ` 创建任务列表
- 输入 `> ` 创建引用，输入三个反引号加回车创建代码块
- 选中文字后按 `Ctrl+B` / `Ctrl+I` 加粗或斜体，`Ctrl+K` 插入链接
- 按 `Ctrl+S` 下载当前 `.md` 文件

> 提示：切换到「源码」可以检查对应的 Markdown，切换回「所见即所得」继续编辑。

| 能力 | 状态 |
| :--- | ---: |
| 块级排版 | 已支持 |
| 行内样式 | 已支持 |
"#;

/// 编辑器视图模式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Live,
    Source,
    Preview,
    Split,
}

impl ViewMode {
    fn as_str(self) -> &'static str {
        match self {
            ViewMode::Live => "live",
            ViewMode::Source => "source",
            ViewMode::Preview => "preview",
            ViewMode::Split => "split",
        }
    }
}

/// 右键菜单出现的区域，决定显示哪一组菜单项。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContextTarget {
    Live,
    Source,
}

/// 一个 tab 对应一份独立文档；Markdown 是持久化的唯一数据源。
#[derive(Clone, Serialize, Deserialize)]
struct DocumentTab {
    name: String,
    markdown: String,
    /// 打开或上次保存时的内容快照，用于判断是否有未保存的更改。
    #[serde(default)]
    baseline: Option<String>,
    /// 是否由本地文件打开（影响关闭提示的措辞）。
    #[serde(default)]
    from_file: bool,
}

impl DocumentTab {
    fn new(name: String, markdown: String, from_file: bool) -> Self {
        Self {
            name,
            baseline: Some(markdown.clone()),
            markdown,
            from_file,
        }
    }

    /// 相对打开/上次保存时是否有更新。
    fn is_dirty(&self) -> bool {
        self.baseline
            .as_ref()
            .is_some_and(|base| base != &self.markdown)
    }

    /// 把当前内容记为已保存。
    fn mark_saved(&mut self) {
        self.baseline = Some(self.markdown.clone());
    }
}

/// 浏览器本地保存的会话状态。
#[derive(Serialize, Deserialize)]
struct SessionState {
    tabs: Vec<DocumentTab>,
    active: usize,
}

/// 浏览器草稿库中的一条记录。
#[derive(Clone, Serialize, Deserialize)]
struct BrowserDraft {
    name: String,
    markdown: String,
}

struct WebApp {
    i18n: I18nManager,
    root: HtmlElement,
    toolbar: HtmlElement,
    /// 专注模式：隐藏工具栏、标签栏、大纲与状态栏，只留正文。
    focus_mode: bool,
    /// 打字机模式：输入时把光标所在行保持在视口中央。
    typewriter_mode: bool,
    tabs_bar: HtmlElement,
    outline: HtmlElement,
    editor: HtmlElement,
    source: HtmlTextAreaElement,
    preview: HtmlElement,
    status: HtmlElement,
    lines: HtmlElement,
    chars: HtmlElement,
    words: HtmlElement,
    file_name: HtmlElement,
    theme_toggle: HtmlElement,
    theme_popup: HtmlElement,
    layout_toggle: HtmlElement,
    layout_popup: HtmlElement,
    layout_width: HtmlInputElement,
    layout_line: HtmlInputElement,
    layout_font: HtmlInputElement,
    layout_width_value: HtmlElement,
    layout_line_value: HtmlElement,
    layout_font_value: HtmlElement,
    layout_reset: HtmlElement,
    /// 编辑区排版偏好（内容宽度比例、正文行距与字号）。
    layout: EditorLayoutPreferences,
    copy_toggle: HtmlElement,
    copy_popup: HtmlElement,
    export_toggle: HtmlElement,
    export_popup: HtmlElement,
    more_toggle: HtmlElement,
    more_popup: HtmlElement,
    print_dialog: HtmlElement,
    print_paper: HtmlSelectElement,
    print_orientation: HtmlSelectElement,
    print_margin: HtmlInputElement,
    print_margin_value: HtmlElement,
    /// 注入到 `<head>` 的动态打印样式（@page 尺寸与边距）。
    print_page_style: HtmlElement,
    print_page: PrintPageSettings,
    /// 打开页面设置时的快照：取消时恢复。
    print_page_snapshot: Option<PrintPageSettings>,
    /// 纸张视图：正文按纸张尺寸与页边距排成居中纸页。
    page_view: bool,
    /// 拼写检查：使用浏览器原生拼写检查（默认关闭）。
    spellcheck: bool,
    /// 自动补全内部插入期间抑制再次配对（execCommand 会再次触发 beforeinput）。
    suppress_pairing: bool,
    context_menu: HtmlElement,
    close_dialog: HtmlElement,
    table_dialog: HtmlElement,
    shortcut_dialog: HtmlElement,
    about_dialog: HtmlElement,
    /// 快速打开面板：按文件名模糊筛选并切换 tab。
    quick_open: HtmlElement,
    quick_open_input: HtmlInputElement,
    quick_open_list: HtmlElement,
    table_rows: HtmlInputElement,
    table_cols: HtmlInputElement,
    draft_panel: HtmlElement,
    draft_list: HtmlElement,
    find_bar: HtmlElement,
    find_input: HtmlInputElement,
    replace_input: HtmlInputElement,
    find_count: HtmlElement,
    find_case: HtmlInputElement,
    find_word: HtmlInputElement,
    find_options: find::FindOptions,
    find_matches: Vec<find::Match>,
    find_current: usize,
    pending_close: Option<usize>,
    table_target: ContextTarget,
    mode: ViewMode,
    tabs: Vec<DocumentTab>,
    active_tab: usize,
    context_target: ContextTarget,
    saved_range: Option<Range>,
    source_selection: Option<(u32, u32)>,
    handlers: Vec<Closure<dyn FnMut(Event)>>,
}

pub fn run() {
    #[cfg(target_family = "wasm")]
    console_error_panic_hook::set_once();

    let app = Rc::new(RefCell::new(WebApp::new()));
    app.borrow_mut().wire(app.clone());
    APP.with(|cell| {
        *cell.borrow_mut() = Some(app);
    });
}

impl WebApp {
    fn new() -> Self {
        let doc = document();
        let root = element(&doc, "div", "app");
        root.set_id("rumark-app");
        root.set_inner_html(SHELL);

        let query_el = |selector: &str| -> HtmlElement {
            root.query_selector(selector)
                .ok()
                .flatten()
                .and_then(|el| el.dyn_into::<HtmlElement>().ok())
                .unwrap_or_else(|| panic!("缺少界面元素: {selector}"))
        };
        let query_textarea = |selector: &str| -> HtmlTextAreaElement {
            root.query_selector(selector)
                .ok()
                .flatten()
                .and_then(|el| el.dyn_into::<HtmlTextAreaElement>().ok())
                .unwrap_or_else(|| panic!("缺少输入框: {selector}"))
        };
        let query_input = |selector: &str| -> HtmlInputElement {
            root.query_selector(selector)
                .ok()
                .flatten()
                .and_then(|el| el.dyn_into::<HtmlInputElement>().ok())
                .unwrap_or_else(|| panic!("缺少输入框: {selector}"))
        };

        let i18n = I18nManager::new_with_language_id("zh-CN");
        let session = load_session();
        let initial = session.tabs[session.active].markdown.clone();
        let mut app = Self {
            i18n,
            toolbar: query_el(".toolbar"),
            tabs_bar: query_el("#tabs"),
            outline: query_el("#outline"),
            editor: query_el("#editor"),
            source: query_textarea("#source"),
            preview: query_el("#preview"),
            status: query_el("#status"),
            lines: query_el("#lines"),
            chars: query_el("#chars"),
            words: query_el("#words"),
            file_name: query_el("#file-name"),
            theme_toggle: query_el("#theme-toggle"),
            theme_popup: query_el("#theme-popup"),
            layout_toggle: query_el("#layout-toggle"),
            layout_popup: query_el("#layout-popup"),
            layout_width: query_input("#layout-width"),
            layout_line: query_input("#layout-line"),
            layout_font: query_input("#layout-font"),
            layout_width_value: query_el("#layout-width-value"),
            layout_line_value: query_el("#layout-line-value"),
            layout_font_value: query_el("#layout-font-value"),
            layout_reset: query_el("#layout-reset"),
            layout: load_layout_preferences(),
            copy_toggle: query_el("#copy-toggle"),
            copy_popup: query_el("#copy-popup"),
            export_toggle: query_el("#export-toggle"),
            export_popup: query_el("#export-popup"),
            more_toggle: query_el("#more-toggle"),
            more_popup: query_el("#more-popup"),
            print_dialog: query_el("#print-dialog-backdrop"),
            print_paper: query_el("#print-paper")
                .dyn_into::<HtmlSelectElement>()
                .expect("纸张选择框"),
            print_orientation: query_el("#print-orientation")
                .dyn_into::<HtmlSelectElement>()
                .expect("方向选择框"),
            print_margin: query_input("#print-margin"),
            print_margin_value: query_el("#print-margin-value"),
            print_page_style: {
                let style = element(&doc, "style", "");
                style.set_id("print-page-style");
                if let Some(head) = doc.query_selector("head").ok().flatten() {
                    let _ = head.append_child(&style);
                }
                style
            },
            print_page: PrintPageSettings::load(),
            print_page_snapshot: None,
            page_view: load_page_view(),
            spellcheck: load_spellcheck(),
            suppress_pairing: false,
            context_menu: query_el("#context-menu"),
            close_dialog: query_el("#close-dialog-backdrop"),
            table_dialog: query_el("#table-dialog-backdrop"),
            shortcut_dialog: query_el("#shortcut-dialog-backdrop"),
            about_dialog: query_el("#about-dialog-backdrop"),
            quick_open: query_el("#quick-open-backdrop"),
            quick_open_input: query_input("#quick-open-input"),
            quick_open_list: query_el("#quick-open-list"),
            table_rows: query_input("#table-rows"),
            table_cols: query_input("#table-cols"),
            draft_panel: query_el("#draft-panel"),
            draft_list: query_el("#draft-list"),
            find_bar: query_el("#find-bar"),
            find_input: query_input("#find-input"),
            replace_input: query_input("#replace-input"),
            find_count: query_el("#find-count"),
            find_case: query_input("#find-case"),
            find_word: query_input("#find-word"),
            find_options: find::FindOptions::default(),
            find_matches: Vec::new(),
            find_current: 0,
            pending_close: None,
            table_target: ContextTarget::Live,
            root,
            focus_mode: load_focus_mode(),
            typewriter_mode: load_typewriter_mode(),
            mode: ViewMode::Live,
            tabs: session.tabs,
            active_tab: session.active,
            context_target: ContextTarget::Live,
            saved_range: None,
            source_selection: None,
            handlers: Vec::new(),
        };

        app.apply_i18n();
        app.restore_theme();
        app.apply_layout();
        app.apply_print_page_settings();
        app.apply_page_view();
        app.apply_spellcheck();
        app.apply_focus_mode();
        app.apply_typewriter_mode();

        app.root
            .set_attribute("data-mode", ViewMode::Live.as_str())
            .expect("设置视图模式失败");
        app.root
            .set_attribute("data-outline", "visible")
            .expect("设置大纲状态失败");
        app.source.set_value(&initial);
        markdown::render_into(&app.editor, &initial, true);
        app.update_status(&initial);
        app.update_mode_buttons();
        app.render_tabs();
        app.render_outline(&initial);

        if let Some(body) = doc.body() {
            let _ = body.append_child(app.root.as_ref());
        }
        let block = app.ensure_trailing_block();
        app.focus_block_end(&block);
        app
    }

    /// 绑定所有事件；闭包在这里保活。
    fn wire(&mut self, app: Rc<RefCell<Self>>) {
        let toolbar = self.toolbar.clone();
        // 工具按钮按下时阻止默认焦点转移，保留正文里的选区供格式化命令使用。
        self.listen(&toolbar, "mousedown", |event: Event| {
            let action = event
                .target()
                .and_then(|node| event_element(&node))
                .and_then(|el| el.closest("[data-action]").ok().flatten())
                .map(|el| attr(&el, "data-action"));
            if matches!(
                action.as_deref(),
                Some("undo")
                    | Some("redo")
                    | Some("bold")
                    | Some("italic")
                    | Some("code")
                    | Some("link")
                    | Some("heading")
                    | Some("quote")
                    | Some("list")
                    | Some("task")
                    | Some("typewriter")
                    | Some("rule")
                    | Some("table")
                    | Some("insert-image")
                    | Some("outline")
            ) {
                event.prevent_default();
            }
        });
        self.listen(&toolbar, "click", {
            let app = app.clone();
            move |event: Event| {
                let action = event
                    .target()
                    .and_then(|node| event_element(&node))
                    .and_then(|el| el.closest("[data-action]").ok().flatten())
                    .map(|el| attr(&el, "data-action"));
                if let Some(action) = action {
                    app.borrow_mut().run_action(&action);
                }
            }
        });

        // 主题用「主题」按钮 + 弹出菜单选择：按钮开合、菜单项切换，都不走 data-action 分发。
        let theme_toggle = self.theme_toggle.clone();
        self.listen(&theme_toggle, "click", {
            let app = app.clone();
            move |_: Event| {
                app.borrow_mut().toggle_theme_menu();
            }
        });
        let theme_popup = self.theme_popup.clone();
        self.listen(&theme_popup, "click", {
            let app = app.clone();
            move |event: Event| {
                let theme = event
                    .target()
                    .and_then(|node| event_element(&node))
                    .and_then(|el| el.closest("[data-theme-value]").ok().flatten())
                    .map(|el| attr(&el, "data-theme-value"));
                if let Some(theme) = theme {
                    let mut app = app.borrow_mut();
                    app.set_theme(&theme);
                    app.hide_theme_menu();
                }
            }
        });

        // 外观面板：按钮开合，滑块拖动实时写入 CSS 变量并持久化到浏览器本地。
        let layout_toggle = self.layout_toggle.clone();
        self.listen(&layout_toggle, "click", {
            let app = app.clone();
            move |_: Event| {
                app.borrow_mut().toggle_layout_menu();
            }
        });
        let layout_width = self.layout_width.clone();
        self.listen(&layout_width, "input", {
            let app = app.clone();
            move |event: Event| {
                let Some(input) = event
                    .target()
                    .and_then(|node| node.dyn_into::<HtmlInputElement>().ok())
                else {
                    return;
                };
                let percent = input.value().parse::<f32>().unwrap_or(100.0);
                let mut app = app.borrow_mut();
                let line_height = app.layout.line_height;
                let font_size = app.layout.font_size;
                app.set_layout(EditorLayoutPreferences {
                    content_width_scale: percent / 100.0,
                    line_height,
                    font_size,
                });
            }
        });
        let layout_line = self.layout_line.clone();
        self.listen(&layout_line, "input", {
            let app = app.clone();
            move |event: Event| {
                let Some(input) = event
                    .target()
                    .and_then(|node| node.dyn_into::<HtmlInputElement>().ok())
                else {
                    return;
                };
                let percent = input.value().parse::<f32>().unwrap_or(175.0);
                let mut app = app.borrow_mut();
                let content_width_scale = app.layout.content_width_scale;
                let font_size = app.layout.font_size;
                app.set_layout(EditorLayoutPreferences {
                    content_width_scale,
                    line_height: percent / 100.0,
                    font_size,
                });
            }
        });
        let layout_font = self.layout_font.clone();
        self.listen(&layout_font, "input", {
            let app = app.clone();
            move |event: Event| {
                let Some(input) = event
                    .target()
                    .and_then(|node| node.dyn_into::<HtmlInputElement>().ok())
                else {
                    return;
                };
                let font_size = input.value().parse::<f32>().unwrap_or(14.0);
                let mut app = app.borrow_mut();
                let content_width_scale = app.layout.content_width_scale;
                let line_height = app.layout.line_height;
                app.set_layout(EditorLayoutPreferences {
                    content_width_scale,
                    line_height,
                    font_size,
                });
            }
        });
        let layout_reset = self.layout_reset.clone();
        self.listen(&layout_reset, "click", {
            let app = app.clone();
            move |_: Event| {
                app.borrow_mut().set_layout(web_default_layout());
            }
        });

        // 一键复制富文本：按钮开合平台菜单，菜单项选择目标平台后复制。
        let copy_toggle = self.copy_toggle.clone();
        self.listen(&copy_toggle, "click", {
            let app = app.clone();
            move |_: Event| {
                app.borrow_mut().toggle_copy_menu();
            }
        });
        let copy_popup = self.copy_popup.clone();
        self.listen(&copy_popup, "click", {
            let app = app.clone();
            move |event: Event| {
                let platform = event
                    .target()
                    .and_then(|node| event_element(&node))
                    .and_then(|el| el.closest("[data-copy-platform]").ok().flatten())
                    .map(|el| attr(&el, "data-copy-platform"));
                if let Some(platform) = platform {
                    app.borrow_mut().copy_rich_html(&platform);
                }
            }
        });

        // 导出菜单：Markdown / HTML 下载与打印为 PDF。
        let export_toggle = self.export_toggle.clone();
        self.listen(&export_toggle, "click", {
            let app = app.clone();
            move |_: Event| {
                app.borrow_mut().toggle_export_menu();
            }
        });
        let export_popup = self.export_popup.clone();
        self.listen(&export_popup, "click", {
            let app = app.clone();
            move |event: Event| {
                let target = event
                    .target()
                    .and_then(|node| event_element(&node))
                    .and_then(|el| el.closest("[data-export]").ok().flatten())
                    .map(|el| attr(&el, "data-export"));
                if let Some(target) = target {
                    app.borrow_mut().run_export(&target);
                }
            }
        });

        // 「更多」菜单：收纳专注 / 打字机 / 快速打开 / 草稿 / 外观 / 帮助等次要入口。
        let more_toggle = self.more_toggle.clone();
        self.listen(&more_toggle, "click", {
            let app = app.clone();
            move |_: Event| {
                app.borrow_mut().toggle_more_menu();
            }
        });
        let more_popup = self.more_popup.clone();
        self.listen(&more_popup, "mousedown", |event: Event| {
            let action = event
                .target()
                .and_then(|node| event_element(&node))
                .and_then(|el| el.closest("[data-action]").ok().flatten())
                .map(|el| attr(&el, "data-action"));
            if action.as_deref() == Some("typewriter") {
                event.prevent_default();
            }
        });
        self.listen(&more_popup, "click", {
            let app = app.clone();
            move |event: Event| {
                let action = event
                    .target()
                    .and_then(|node| event_element(&node))
                    .and_then(|el| el.closest("[data-action]").ok().flatten())
                    .map(|el| attr(&el, "data-action"));
                if let Some(action) = action {
                    let mut app = app.borrow_mut();
                    app.hide_more_menu();
                    app.run_action(&action);
                }
            }
        });

        // 打印页面设置：纸张 / 方向 / 边距即时生效并保存到浏览器本地。
        let print_paper = self.print_paper.clone();
        self.listen(&print_paper, "change", {
            let app = app.clone();
            move |event: Event| {
                if let Some(select) = event
                    .target()
                    .and_then(|node| node.dyn_into::<HtmlSelectElement>().ok())
                {
                    let mut app = app.borrow_mut();
                    app.print_page.paper = select.value();
                    app.print_page.save();
                    app.apply_print_page_settings();
                }
            }
        });
        let print_orientation = self.print_orientation.clone();
        self.listen(&print_orientation, "change", {
            let app = app.clone();
            move |event: Event| {
                if let Some(select) = event
                    .target()
                    .and_then(|node| node.dyn_into::<HtmlSelectElement>().ok())
                {
                    let mut app = app.borrow_mut();
                    app.print_page.landscape = select.value() == "landscape";
                    app.print_page.save();
                    app.apply_print_page_settings();
                }
            }
        });
        let print_margin = self.print_margin.clone();
        self.listen(&print_margin, "input", {
            let app = app.clone();
            move |event: Event| {
                if let Some(input) = event
                    .target()
                    .and_then(|node| node.dyn_into::<HtmlInputElement>().ok())
                {
                    let mut app = app.borrow_mut();
                    app.print_page.margin_mm = input.value().parse::<u32>().unwrap_or(0).min(30);
                    app.print_page.save();
                    app.apply_print_page_settings();
                }
            }
        });
        let print_dialog = self.print_dialog.clone();
        self.listen(&print_dialog, "click", {
            let app = app.clone();
            move |event: Event| {
                let target = event.target().and_then(|node| event_element(&node));
                let action = target
                    .as_ref()
                    .and_then(|el| el.closest("[data-print-action]").ok().flatten())
                    .map(|el| attr(&el, "data-print-action"));
                let mut app = app.borrow_mut();
                match action.as_deref() {
                    Some("confirm") => app.close_print_dialog(false),
                    Some("cancel") => app.close_print_dialog(true),
                    // 点击遮罩空白处等价于取消。
                    _ if target
                        .as_ref()
                        .is_some_and(|el| el.id() == "print-dialog-backdrop") =>
                    {
                        app.close_print_dialog(true)
                    }
                    _ => {}
                }
            }
        });

        let editor = self.editor.clone();
        self.listen(&editor, "input", {
            let app = app.clone();
            move |event: Event| {
                let mut app = app.borrow_mut();
                // Mermaid 源码就在 <code> 里编辑：只重画所属块的预览，不重建整篇文档，
                // 这样光标与选区不会被破坏。
                if let Some(el) = event.target().and_then(|node| event_element(&node))
                    && let Some(block) = el.closest("[data-block]").ok().flatten()
                {
                    markdown::refresh_mermaid_block(&block);
                }
                app.apply_markdown_shortcuts();
                app.on_editor_input();
            }
        });
        self.listen(&editor, "keydown", {
            let app = app.clone();
            move |event: Event| {
                if let Ok(key) = event.dyn_into::<KeyboardEvent>() {
                    app.borrow_mut().on_editor_keydown(&key);
                }
            }
        });
        // 成对符号自动补全：在浏览器插入字符前拦截，插入成对符号并调整光标。
        let editor = self.editor.clone();
        self.listen(&editor, "beforeinput", {
            let app = app.clone();
            move |event: Event| {
                let Ok(input) = event.dyn_into::<web_sys::InputEvent>() else {
                    return;
                };
                if input.is_composing() || input.input_type() != "insertText" {
                    return;
                }
                let Some(data) = input.data() else {
                    return;
                };
                if app.borrow_mut().apply_auto_pair(&data) {
                    input.prevent_default();
                }
            }
        });
        self.listen(&editor, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                // 点击正文空白处时，把光标送回最后一个可编辑块，而不是停在编辑器根节点。
                if el.closest("[data-block]").ok().flatten().is_none() {
                    let mut app = app.borrow_mut();
                    let block = app.ensure_trailing_block();
                    app.focus_block_end(&block);
                    return;
                }
                if el.closest(".md-check").ok().flatten().is_some() {
                    if let Some(block) = closest_block(&Node::from(el)) {
                        app.borrow_mut().toggle_task(&block);
                    }
                    return;
                }
                if let Some(wiki) = el.closest("a[data-wiki]").ok().flatten() {
                    event.prevent_default();
                    let target = wiki.get_attribute("data-wiki").unwrap_or_default();
                    app.borrow_mut().follow_wiki_link(&target);
                    return;
                }
                if el.closest("a").ok().flatten().is_some() {
                    event.prevent_default();
                }
            }
        });

        let editor = self.editor.clone();
        self.listen(&editor, "contextmenu", {
            let app = app.clone();
            move |event: Event| {
                if let Ok(mouse) = event.dyn_into::<MouseEvent>() {
                    app.borrow_mut()
                        .show_context_menu(ContextTarget::Live, &mouse);
                }
            }
        });

        let source = self.source.clone();
        self.listen(&source, "input", {
            let app = app.clone();
            move |_event: Event| {
                app.borrow_mut().on_source_input();
            }
        });
        let source = self.source.clone();
        self.listen(&source, "contextmenu", {
            let app = app.clone();
            move |event: Event| {
                if let Ok(mouse) = event.dyn_into::<MouseEvent>() {
                    app.borrow_mut()
                        .show_context_menu(ContextTarget::Source, &mouse);
                }
            }
        });
        let source = self.source.clone();
        self.listen(&source, "scroll", {
            let app = app.clone();
            move |_event: Event| {
                app.borrow().sync_split_scroll();
            }
        });

        let menu = self.context_menu.clone();
        self.listen(&menu, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                // 分组标题：向右（空间不足时向左）浮出二级菜单，不触发具体动作。
                if let Some(toggle) = el.closest(".menu-group-toggle").ok().flatten() {
                    let group = attr(&toggle, "data-group");
                    let menu = app.borrow();
                    let Ok(Some(items)) = menu
                        .context_menu
                        .query_selector(&format!(".menu-group-items[data-group='{group}']"))
                    else {
                        return;
                    };
                    let opening = items.has_attribute("hidden");
                    // 一次只保留一个二级菜单。
                    if let Ok(nodes) = menu.context_menu.query_selector_all(".menu-group-items") {
                        for index in 0..nodes.length() {
                            if let Some(node) = nodes.get(index)
                                && let Some(other) = node.dyn_ref::<HtmlElement>()
                            {
                                other.set_hidden(true);
                            }
                        }
                    }
                    if let Ok(nodes) = menu.context_menu.query_selector_all(".menu-group-toggle") {
                        for index in 0..nodes.length() {
                            if let Some(node) = nodes.get(index)
                                && let Some(other) = node.dyn_ref::<HtmlElement>()
                            {
                                other.remove_attribute("data-expanded").ok();
                            }
                        }
                    }
                    if opening {
                        // 右边缘放不下时翻到左侧展开。
                        let rect = toggle.get_bounding_client_rect();
                        let viewport_width = web_sys::window()
                            .and_then(|window| window.inner_width().ok())
                            .and_then(|value| value.as_f64())
                            .unwrap_or(1024.0);
                        items
                            .class_list()
                            .toggle_with_force("flip", rect.right() + 190.0 > viewport_width)
                            .ok();
                        items.remove_attribute("hidden").ok();
                        toggle.set_attribute("data-expanded", "true").ok();
                    }
                    return;
                }
                let Some(item) = el.closest("[data-context]").ok().flatten() else {
                    return;
                };
                let action = attr(&item, "data-context");
                let mut app = app.borrow_mut();
                app.hide_context_menu();
                app.run_context_action(&action);
            }
        });

        let tabs_bar = self.tabs_bar.clone();
        self.listen(&tabs_bar, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if el
                    .closest("[data-action='new-tab']")
                    .ok()
                    .flatten()
                    .is_some()
                {
                    app.borrow_mut().new_tab();
                    return;
                }
                if el
                    .closest("[data-action='close-tab']")
                    .ok()
                    .flatten()
                    .is_some()
                {
                    if let Some(tab) = el.closest("[data-tab]").ok().flatten()
                        && let Ok(index) = attr(&tab, "data-tab").parse::<usize>()
                    {
                        app.borrow_mut().close_tab(index);
                    }
                    return;
                }
                if let Some(tab) = el.closest("[data-tab]").ok().flatten()
                    && let Ok(index) = attr(&tab, "data-tab").parse::<usize>()
                {
                    app.borrow_mut().activate_tab(index, true);
                }
            }
        });

        let outline = self.outline.clone();
        self.listen(&outline, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if let Some(tag) = el
                    .closest("[data-tag]")
                    .ok()
                    .flatten()
                    .and_then(|chip| chip.get_attribute("data-tag"))
                {
                    app.borrow_mut().open_quick_open_with(&format!("#{tag}"));
                    return;
                }
                let Some(item) = el.closest("[data-outline-index]").ok().flatten() else {
                    return;
                };
                if let Ok(index) = attr(&item, "data-outline-index").parse::<usize>() {
                    app.borrow_mut().goto_outline(index);
                }
            }
        });

        let editor = self.editor.clone();
        let scroll_target = editor.clone();
        let scroll_editor = editor.clone();
        self.listen(&scroll_target, "scroll", {
            let app = app.clone();
            move |_event: Event| {
                app.borrow().update_outline_active(&scroll_editor);
            }
        });
        let preview = self.preview.clone();
        let scroll_target = preview.clone();
        let scroll_preview = preview.clone();
        self.listen(&scroll_target, "scroll", {
            let app = app.clone();
            move |_event: Event| {
                app.borrow().update_outline_active(&scroll_preview);
            }
        });

        let close_dialog = self.close_dialog.clone();
        self.listen(&close_dialog, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if el.id() == "close-dialog-backdrop" {
                    app.borrow_mut().run_close_action("cancel");
                    return;
                }
                if let Some(button) = el.closest("[data-close-action]").ok().flatten() {
                    let action = attr(&button, "data-close-action");
                    app.borrow_mut().run_close_action(&action);
                }
            }
        });

        // 输入框每次获得焦点都全选，避免用户在默认值后直接输入拼成 23 / 52 之类的越界值。
        let rows_target = self.table_rows.clone();
        let rows_select = self.table_rows.clone();
        self.listen(&rows_target, "focus", move |_| rows_select.select());
        let cols_target = self.table_cols.clone();
        let cols_select = self.table_cols.clone();
        self.listen(&cols_target, "focus", move |_| cols_select.select());

        let table_dialog = self.table_dialog.clone();
        self.listen(&table_dialog, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if el.id() == "table-dialog-backdrop" {
                    app.borrow_mut().hide_table_dialog();
                    return;
                }
                if let Some(button) = el.closest("[data-table-action]").ok().flatten() {
                    let action = attr(&button, "data-table-action");
                    app.borrow_mut().run_table_action(&action);
                }
            }
        });

        // 快速打开：输入即筛选，点击条目切换 tab，点背景或 Esc 关闭。
        let quick_open = self.quick_open.clone();
        self.listen(&quick_open, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if el.closest("[data-quick-open]").ok().flatten().is_some() {
                    app.borrow_mut().hide_quick_open();
                    return;
                }
                if let Some(item) = el.closest("[data-quick-open-index]").ok().flatten() {
                    let index = attr(&item, "data-quick-open-index")
                        .parse::<usize>()
                        .unwrap_or(0);
                    app.borrow_mut().open_quick_open_hit(index);
                }
            }
        });
        let quick_open_input = self.quick_open_input.clone();
        self.listen(&quick_open_input, "input", {
            let app = app.clone();
            move |_event: Event| app.borrow_mut().render_quick_open_list()
        });
        self.listen(&quick_open_input, "keydown", {
            let app = app.clone();
            move |event: Event| {
                let Ok(key) = event.dyn_into::<KeyboardEvent>() else {
                    return;
                };
                if key.key() == "Enter" {
                    key.prevent_default();
                    app.borrow_mut().open_quick_open_hit(0);
                } else if key.key() == "Escape" {
                    key.prevent_default();
                    app.borrow_mut().hide_quick_open();
                }
            }
        });

        let shortcut_dialog = self.shortcut_dialog.clone();
        self.listen(&shortcut_dialog, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if el.id() == "shortcut-dialog-backdrop"
                    || el
                        .closest("[data-shortcut-action]")
                        .ok()
                        .flatten()
                        .is_some()
                {
                    app.borrow_mut().hide_shortcut_help();
                }
            }
        });

        let about_dialog = self.about_dialog.clone();
        self.listen(&about_dialog, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if el.id() == "about-dialog-backdrop"
                    || el.closest("[data-about-action]").ok().flatten().is_some()
                {
                    app.borrow_mut().hide_about_dialog();
                }
            }
        });

        let draft_panel = self.draft_panel.clone();
        self.listen(&draft_panel, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                let Some(button) = el.closest("[data-draft-action]").ok().flatten() else {
                    return;
                };
                let action = attr(&button, "data-draft-action");
                if let Ok(index) = attr(&button, "data-draft-index").parse::<usize>() {
                    app.borrow_mut().run_draft_action(&action, index);
                }
            }
        });

        // 查找栏按钮：上一处/下一处/替换/全部替换/关闭。
        let find_bar = self.find_bar.clone();
        self.listen(&find_bar, "click", {
            let app = app.clone();
            move |event: Event| {
                let Some(node) = event.target() else { return };
                let Some(el) = event_element(&node) else {
                    return;
                };
                if let Some(button) = el.closest("[data-find]").ok().flatten() {
                    let action = attr(&button, "data-find");
                    app.borrow_mut().run_find_action(&action);
                }
            }
        });
        // 查找词输入即时刷新命中；回车下一处，Shift+回车上一处。
        let find_input = self.find_input.clone();
        self.listen(&find_input, "input", {
            let app = app.clone();
            move |_event: Event| app.borrow_mut().recompute_find(true)
        });
        self.listen(&find_input, "keydown", {
            let app = app.clone();
            move |event: Event| {
                let Ok(key) = event.dyn_into::<KeyboardEvent>() else {
                    return;
                };
                if key.key() == "Enter" {
                    key.prevent_default();
                    app.borrow_mut().find_step(key.shift_key());
                }
            }
        });
        // 选项切换重新匹配。
        for toggle in [self.find_case.clone(), self.find_word.clone()] {
            self.listen(&toggle, "change", {
                let app = app.clone();
                move |_event: Event| app.borrow_mut().recompute_find(true)
            });
        }

        if let Some(window) = web_sys::window() {
            self.listen(&window, "keydown", {
                let app = app.clone();
                move |event: Event| {
                    let Ok(key) = event.dyn_into::<KeyboardEvent>() else {
                        return;
                    };
                    let ctrl = key.ctrl_key() || key.meta_key();
                    let pressed = key.key().to_lowercase();
                    if ctrl && key.shift_key() && pressed == "f" {
                        // Ctrl+Shift+F：切换专注模式（必须先于 Ctrl+F 判断）。
                        key.prevent_default();
                        app.borrow_mut().toggle_focus_mode();
                    } else if ctrl && key.shift_key() && pressed == "y" {
                        // Ctrl+Shift+Y：切换打字机模式。
                        key.prevent_default();
                        app.borrow_mut().toggle_typewriter_mode();
                    } else if ctrl && pressed == "f" {
                        // 浏览器保留键，必须阻止默认查找栏；Web 编辑器自己接管。
                        key.prevent_default();
                        app.borrow_mut().open_find(false);
                    } else if ctrl && pressed == "h" {
                        key.prevent_default();
                        app.borrow_mut().open_find(true);
                    } else if key.key() == "F3" || (ctrl && pressed == "g") {
                        key.prevent_default();
                        app.borrow_mut().find_step(key.shift_key());
                    } else if ctrl && pressed == "p" {
                        // Ctrl+P：浏览器打印保留键，接管为快速打开。
                        key.prevent_default();
                        app.borrow_mut().open_quick_open();
                    } else if ctrl && pressed == "s" {
                        key.prevent_default();
                        app.borrow_mut().download_file();
                    } else if ctrl && key.key() == "/" {
                        key.prevent_default();
                        app.borrow_mut().toggle_source_mode();
                    } else if key.key() == "F1" {
                        key.prevent_default();
                        app.borrow_mut().toggle_shortcut_help();
                    } else if key.key() == "Escape" {
                        // 专注模式下按 Esc 退出；否则走常规弹层关闭。
                        let mut app = app.borrow_mut();
                        if app.quick_open_visible() {
                            app.hide_quick_open();
                        } else if app.focus_mode {
                            app.toggle_focus_mode();
                        } else {
                            app.cancel_overlays();
                        }
                    }
                }
            });
            self.listen(&window, "click", {
                let app = app.clone();
                move |event: Event| {
                    // 正文目录条目：点击跳到对应标题（复用大纲的定位逻辑）。
                    if let Some(index) = event
                        .target()
                        .and_then(|node| event_element(&node))
                        .and_then(|el| el.closest(".md-toc-entry").ok().flatten())
                        .and_then(|el| attr(&el, "data-toc-index").parse::<usize>().ok())
                    {
                        app.borrow_mut().goto_outline(index);
                        return;
                    }
                    let inside = event
                        .target()
                        .and_then(|node| event_element(&node))
                        .map(|el| {
                            el.closest("[data-action='drafts']")
                                .ok()
                                .flatten()
                                .is_some()
                                || el.closest("#draft-panel").ok().flatten().is_some()
                                || el.closest("#theme-toggle").ok().flatten().is_some()
                                || el.closest("#theme-popup").ok().flatten().is_some()
                                || el.closest("#layout-toggle").ok().flatten().is_some()
                                || el.closest("#layout-popup").ok().flatten().is_some()
                                || el.closest("#copy-toggle").ok().flatten().is_some()
                                || el.closest("#copy-popup").ok().flatten().is_some()
                                || el.closest("#export-toggle").ok().flatten().is_some()
                                || el.closest("#export-popup").ok().flatten().is_some()
                                || el.closest("#more-toggle").ok().flatten().is_some()
                                || el.closest("#more-popup").ok().flatten().is_some()
                                // 右键菜单内部点击（如展开分组）不能把菜单关掉。
                                || el.closest("#context-menu").ok().flatten().is_some()
                        })
                        .unwrap_or(false);
                    let mut app = app.borrow_mut();
                    if !inside {
                        app.hide_context_menu();
                        app.hide_draft_panel();
                        app.hide_theme_menu();
                        app.hide_layout_menu();
                        app.hide_copy_menu();
                        app.hide_export_menu();
                        app.hide_more_menu();
                    }
                }
            });
            self.listen(&window, "dragover", {
                let app = app.clone();
                move |event: Event| {
                    event.prevent_default();
                    app.borrow()
                        .root
                        .class_list()
                        .toggle_with_force("dragging", true)
                        .ok();
                }
            });
            self.listen(&window, "dragleave", {
                let app = app.clone();
                move |event: Event| {
                    let leaving = event
                        .dyn_ref::<MouseEvent>()
                        .and_then(|mouse| mouse.related_target())
                        .is_none();
                    if leaving {
                        app.borrow()
                            .root
                            .class_list()
                            .toggle_with_force("dragging", false)
                            .ok();
                    }
                }
            });
            self.listen(&window, "dragend", {
                let app = app.clone();
                move |_event: Event| {
                    app.borrow()
                        .root
                        .class_list()
                        .toggle_with_force("dragging", false)
                        .ok();
                }
            });
            self.listen(&window, "drop", {
                let app = app.clone();
                move |event: Event| {
                    event.prevent_default();
                    app.borrow()
                        .root
                        .class_list()
                        .toggle_with_force("dragging", false)
                        .ok();
                    let Ok(drag) = event.dyn_into::<DragEvent>() else {
                        return;
                    };
                    let Some(files) = drag.data_transfer().and_then(|data| data.files()) else {
                        return;
                    };
                    let all_files: Vec<web_sys::File> = (0..files.length())
                        .filter_map(|index| files.get(index))
                        .collect();
                    let markdown_files: Vec<web_sys::File> = all_files
                        .iter()
                        .filter(|file| is_markdown_file(file))
                        .cloned()
                        .collect();
                    let image_files: Vec<web_sys::File> = all_files
                        .iter()
                        .filter(|file| is_image_file(file))
                        .cloned()
                        .collect();
                    if markdown_files.is_empty() && image_files.is_empty() {
                        app.borrow_mut().set_status("web_status_unsupported");
                        return;
                    }
                    let app = app.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let mut loaded = 0;
                        let mut imported_html = false;
                        let mut imported_docx = false;
                        let mut failed_docx = false;
                        for file in markdown_files {
                            let raw_name = file.name();
                            if is_docx_file_name(&raw_name) {
                                let converted = read_file_bytes(&file).await.and_then(|bytes| {
                                    crate::import::docx::docx_to_markdown(&bytes)
                                });
                                if let Some(markdown) = converted {
                                    app.borrow_mut()
                                        .load_document(&docx_document_name(&raw_name), &markdown);
                                    imported_docx = true;
                                    loaded += 1;
                                } else {
                                    failed_docx = true;
                                }
                                continue;
                            }
                            if let Some(text) = read_file_text(&file).await {
                                let html = is_html_file_name(&raw_name);
                                let markdown = if html {
                                    crate::import::html_to_markdown(&text)
                                } else {
                                    text
                                };
                                let name = if html {
                                    html_document_name(&raw_name)
                                } else {
                                    raw_name
                                };
                                app.borrow_mut().load_document(&name, &markdown);
                                imported_html |= html;
                                loaded += 1;
                            }
                        }
                        // 图片内联为 data URI 插入到当前文档光标处，避免浏览器读不到本地路径。
                        let mut inserted = 0;
                        for file in image_files {
                            if let Some(url) = read_file_data_url(&file).await {
                                let name = file.name();
                                if app.borrow_mut().insert_inline_image(&name, &url) {
                                    inserted += 1;
                                }
                            }
                        }
                        if loaded > 0 {
                            if imported_docx {
                                app.borrow_mut().set_status("web_status_docx_imported");
                            } else if imported_html {
                                app.borrow_mut().set_status("web_status_html_imported");
                            } else {
                                app.borrow_mut().set_status("web_status_files_loaded");
                            }
                        } else if failed_docx {
                            app.borrow_mut().set_status("web_status_import_failed");
                        } else if inserted > 0 {
                            app.borrow_mut().set_status("web_status_image_inserted");
                        }
                    });
                }
            });
        }
    }

    fn listen<F>(&mut self, target: &EventTarget, name: &'static str, callback: F)
    where
        F: FnMut(Event) + 'static,
    {
        let closure = Closure::<dyn FnMut(Event)>::new(callback);
        let _ = target.add_event_listener_with_callback(name, closure.as_ref().unchecked_ref());
        self.handlers.push(closure);
    }

    fn t(&self, key: &str) -> String {
        self.i18n.t(key, &[])
    }

    /// 带占位符参数的词条翻译。
    fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.i18n.t(key, args)
    }

    fn apply_i18n(&mut self) {
        let keys: Vec<(HtmlElement, String, bool)> = self
            .root
            .query_selector_all("[data-i18n]")
            .ok()
            .map(|list| {
                (0..list.length())
                    .filter_map(|index| list.get(index))
                    .filter_map(|node| node.dyn_into::<HtmlElement>().ok())
                    .map(|el| {
                        let key = attr(&el, "data-i18n");
                        let value = self.i18n.t(&key, &[]);
                        let html = el.has_attribute("data-i18n-html");
                        (el, value, html)
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (el, value, html) in keys {
            // 显式标记的文案来自内置 i18n（非用户输入），允许渲染 <kbd> 等内联标签。
            if html {
                el.set_inner_html(&value);
            } else {
                el.set_text_content(Some(&value));
            }
        }
        // title 提示单独处理：同一元素可能既有可见文案，也有鼠标悬停提示。
        if let Ok(nodes) = self.root.query_selector_all("[data-i18n-title]") {
            for index in 0..nodes.length() {
                let Some(node) = nodes.get(index) else {
                    continue;
                };
                let Ok(el) = node.dyn_into::<HtmlElement>() else {
                    continue;
                };
                let key = attr(&el, "data-i18n-title");
                el.set_attribute("title", &self.i18n.t(&key, &[])).ok();
            }
        }
        // Front Matter 块标题由伪元素绘制，文案经 CSS 变量注入。
        let _ = self
            .root
            .style()
            .set_property("--fm-label", &self.i18n.t("web_front_matter_label", &[]));
    }

    fn restore_theme(&mut self) {
        let theme = load_theme().unwrap_or_else(|| "light".to_string());
        self.set_theme(&theme);
    }

    /// 切换专注模式：给根元素打 data-focus 标记，由 CSS 隐藏工具栏等外围 UI。
    fn toggle_focus_mode(&mut self) {
        self.focus_mode = !self.focus_mode;
        self.apply_focus_mode();
        save_focus_mode(self.focus_mode);
        if self.focus_mode {
            // 进入专注模式时收起大纲，避免它作为覆盖层仍挡住正文。
            let _ = self.root.set_attribute("data-outline", "hidden");
        }
    }

    /// 把当前专注模式状态同步到根元素属性。
    fn apply_focus_mode(&self) {
        if self.focus_mode {
            let _ = self.root.set_attribute("data-focus", "true");
        } else {
            let _ = self.root.remove_attribute("data-focus");
        }
        self.set_toolbar_active("focus", self.focus_mode);
    }

    /// 同步工具栏按钮的激活高亮状态（按钮可能在「更多」弹层里，故查根节点）。
    fn set_toolbar_active(&self, action: &str, active: bool) {
        if let Ok(Some(node)) = self
            .root
            .query_selector(&format!("[data-action='{action}']"))
            && let Ok(button) = node.dyn_into::<Element>()
        {
            button.class_list().toggle_with_force("active", active).ok();
        }
    }

    /// 切换打字机模式：输入后把光标行滚动到编辑器视口中央。
    fn toggle_typewriter_mode(&mut self) {
        self.typewriter_mode = !self.typewriter_mode;
        self.apply_typewriter_mode();
        save_typewriter_mode(self.typewriter_mode);
        if self.typewriter_mode {
            self.center_caret_in_view();
        }
    }

    /// 同步打字机模式标记到根元素，供 CSS 与脚本读取。
    fn apply_typewriter_mode(&self) {
        if self.typewriter_mode {
            let _ = self.root.set_attribute("data-typewriter", "true");
        } else {
            let _ = self.root.remove_attribute("data-typewriter");
        }
        self.set_toolbar_active("typewriter", self.typewriter_mode);
    }

    /// 把当前光标所在行滚动到 editors 视口纵向中央。
    fn center_caret_in_view(&self) {
        let Some(selection) = web_sys::window()
            .and_then(|w| w.get_selection().ok())
            .flatten()
        else {
            return;
        };
        let Ok(range) = selection.get_range_at(0) else {
            return;
        };
        let Ok(mut caret) = range.start_container() else {
            return;
        };
        // 光标落在文本节点时取父元素，落在元素节点时直接用它。
        if caret.node_type() == web_sys::Node::TEXT_NODE
            && let Some(parent) = caret.parent_element()
        {
            caret = web_sys::Node::from(parent);
        }
        // 选区不在正文里（例如焦点在查找框）时不要跟着乱滚。
        if !self.editor.contains(Some(&caret)) {
            return;
        }
        let Ok(el) = caret.dyn_into::<web_sys::Element>() else {
            return;
        };
        let line = el.closest("[data-block]").ok().flatten().unwrap_or(el);
        // 实际滚动容器就是正文根节点 `.doc` 自身，`.pane` 只负责布局不滚动。
        let line_rect = line.get_bounding_client_rect();
        let pane_rect = self.editor.get_bounding_client_rect();
        if line_rect.height() <= 0.0 || pane_rect.height() <= 0.0 {
            return;
        }
        let target = line_rect.top() - pane_rect.top() + self.editor.scroll_top() as f64
            - (pane_rect.height() - line_rect.height()) / 2.0;
        web_sys::Element::set_scroll_top(&self.editor, target.max(0.0) as i32);
    }

    /// Web 端内置主题，与 index.html 的 `body[data-theme]` 选择器及主题菜单项的 data-theme-value 一一对应。
    const WEB_THEMES: [&str; 4] = ["light", "dark", "sepia", "nord"];

    fn set_theme(&mut self, theme: &str) {
        // 兼容旧存的非法值：不在列表内一律回退浅色。
        let theme = if Self::WEB_THEMES.contains(&theme) {
            theme
        } else {
            "light"
        };
        if let Some(body) = document().body() {
            body.set_attribute("data-theme", theme).ok();
        }
        // 同步移动端浏览器地址栏/状态栏底色，冷启动与切主题时都不突兀。
        let chrome_color = match theme {
            "dark" => "#1e1e1e",
            "sepia" => "#fbf4e6",
            "nord" => "#2e3440",
            _ => "#ffffff",
        };
        if let Ok(Some(meta)) = document().query_selector("meta[name=\"theme-color\"]")
            && let Ok(meta) = meta.dyn_into::<web_sys::HtmlElement>()
        {
            meta.set_attribute("content", chrome_color).ok();
        }
        // 菜单项标记当前主题（勾选由 CSS 的 [data-active] 呈现）。
        if let Ok(nodes) = self.theme_popup.query_selector_all("[data-theme-value]") {
            for index in 0..nodes.length() {
                let Some(node) = nodes.get(index) else {
                    continue;
                };
                let Ok(el) = node.dyn_into::<HtmlElement>() else {
                    continue;
                };
                if attr(&el, "data-theme-value") == theme {
                    set_attr(&el, "data-active", "true");
                } else {
                    let _ = el.remove_attribute("data-active");
                }
            }
        }
        save_theme(theme);
    }

    /// 把当前排版偏好写入 CSS 变量并同步外观面板控件。
    fn apply_layout(&mut self) {
        let layout = self.layout.sanitized_or(web_default_layout());
        self.layout = layout;
        let style = self.root.style();
        let _ = style.set_property(
            "--content-width",
            &format!("{:.0}px", 820.0 * layout.content_width_scale),
        );
        let _ = style.set_property("--line-height", &layout.line_height.to_string());
        let _ = style.set_property("--font-size", &format!("{}px", layout.font_size));
        let font_size_label = if (layout.font_size.fract()).abs() < 0.01 {
            format!("{:.0}px", layout.font_size)
        } else {
            format!("{:.1}px", layout.font_size)
        };
        self.layout_width
            .set_value(&format!("{:.0}", layout.content_width_scale * 100.0));
        self.layout_line
            .set_value(&format!("{:.0}", layout.line_height * 100.0));
        self.layout_font.set_value(&format!("{}", layout.font_size));
        self.layout_width_value
            .set_text_content(Some(&format!("{:.0}%", layout.content_width_scale * 100.0)));
        self.layout_line_value
            .set_text_content(Some(&format!("{:.2}", layout.line_height)));
        self.layout_font_value
            .set_text_content(Some(&font_size_label));
    }

    /// 更新排版偏好：实时应用并持久化到浏览器本地。
    fn set_layout(&mut self, layout: EditorLayoutPreferences) {
        self.layout = layout.sanitized_or(web_default_layout());
        self.apply_layout();
        save_layout_preferences(self.layout);
    }

    /// 开合外观面板，同时收起其他浮层。
    fn toggle_layout_menu(&mut self) {
        self.hide_theme_menu();
        self.hide_copy_menu();
        self.hide_more_menu();
        if self.layout_popup.has_attribute("hidden") {
            self.layout_popup.remove_attribute("hidden").ok();
        } else {
            self.hide_layout_menu();
        }
    }

    fn hide_layout_menu(&mut self) {
        self.layout_popup.set_attribute("hidden", "").ok();
    }

    /// 开合主题菜单。用 hidden 属性而非 CSS 类，避免与主题切换时的样式重算耦合。
    fn toggle_theme_menu(&mut self) {
        self.hide_layout_menu();
        self.hide_more_menu();
        if self.theme_popup.has_attribute("hidden") {
            self.theme_popup.remove_attribute("hidden").ok();
        } else {
            self.theme_popup.set_attribute("hidden", "").ok();
        }
    }

    fn hide_theme_menu(&mut self) {
        self.theme_popup.set_attribute("hidden", "").ok();
    }

    fn toggle_copy_menu(&mut self) {
        // 打开复制菜单时先收起其他菜单，避免多个浮层叠在一起。
        self.hide_theme_menu();
        self.hide_layout_menu();
        self.hide_more_menu();
        if self.copy_popup.has_attribute("hidden") {
            self.copy_popup.remove_attribute("hidden").ok();
        } else {
            self.copy_popup.set_attribute("hidden", "").ok();
        }
    }

    fn hide_copy_menu(&mut self) {
        self.copy_popup.set_attribute("hidden", "").ok();
    }

    fn toggle_export_menu(&mut self) {
        // 与复制菜单互斥，避免两个浮层叠在一起。
        self.hide_copy_menu();
        self.hide_theme_menu();
        self.hide_layout_menu();
        self.hide_more_menu();
        if self.export_popup.has_attribute("hidden") {
            // 菜单贴住「导出」按钮，而不是固定停在工具栏最右侧。
            let rect = self.export_toggle.get_bounding_client_rect();
            let viewport_width = web_sys::window()
                .and_then(|window| window.inner_width().ok())
                .and_then(|value| value.as_f64())
                .unwrap_or_else(|| rect.right());
            let style = self.export_popup.style();
            let _ = style.set_property("top", &format!("{}px", rect.bottom() + 4.0));
            let _ = style.set_property(
                "right",
                &format!("{}px", (viewport_width - rect.right()).max(8.0)),
            );
            let _ = style.set_property("left", "auto");
            self.export_popup.remove_attribute("hidden").ok();
        } else {
            self.export_popup.set_attribute("hidden", "").ok();
        }
    }

    fn hide_export_menu(&mut self) {
        self.export_popup.set_attribute("hidden", "").ok();
    }

    /// 把打印页面设置同步到下拉框、滑块、动态样式与纸张视图。
    fn apply_print_page_settings(&self) {
        self.print_page_style
            .set_text_content(Some(&self.print_page.css()));
        self.print_page.apply_sheet_variables(&self.root);
        self.print_paper.set_value(&self.print_page.paper);
        self.print_orientation
            .set_value(if self.print_page.landscape {
                "landscape"
            } else {
                "portrait"
            });
        self.print_margin
            .set_value(&self.print_page.margin_mm.to_string());
        self.print_margin_value
            .set_text_content(Some(&format!("{} mm", self.print_page.margin_mm)));
    }

    /// 打开打印页面设置对话框（记录当前值供取消时恢复）。
    fn open_print_dialog(&mut self) {
        self.print_page_snapshot = Some(self.print_page.clone());
        self.print_dialog.remove_attribute("hidden").ok();
    }

    /// 关闭页面设置对话框；`restore` 为真时撤销未确认的修改。
    fn close_print_dialog(&mut self, restore: bool) {
        if restore && let Some(snapshot) = self.print_page_snapshot.take() {
            self.print_page = snapshot;
            self.apply_print_page_settings();
        }
        self.print_page_snapshot = None;
        self.print_dialog.set_attribute("hidden", "").ok();
    }

    /// 直接隐藏（Esc / 点击遮罩），保留已生效的设置。
    fn hide_print_dialog(&mut self) {
        self.print_page_snapshot = None;
        self.print_dialog.set_attribute("hidden", "").ok();
    }

    /// 切换纸张视图：写作区按纸张尺寸与页边距排版。
    fn toggle_page_view(&mut self) {
        self.page_view = !self.page_view;
        self.apply_page_view();
        save_page_view(self.page_view);
    }

    /// 切换拼写检查（浏览器原生检查：系统词典 + 右键建议）。
    fn toggle_spellcheck(&mut self) {
        self.spellcheck = !self.spellcheck;
        self.apply_spellcheck();
        save_spellcheck(self.spellcheck);
    }

    /// 同步拼写检查开关：编辑区与源码框由浏览器原生检查，代码块自身保持关闭。
    fn apply_spellcheck(&self) {
        let value = if self.spellcheck { "true" } else { "false" };
        self.editor.set_attribute("spellcheck", value).ok();
        self.source.set_attribute("spellcheck", value).ok();
        self.set_toolbar_active("spellcheck", self.spellcheck);
    }

    /// 同步纸张视图标记与按钮高亮。
    fn apply_page_view(&self) {
        if self.page_view {
            self.root.set_attribute("data-page", "true").ok();
        } else {
            self.root.remove_attribute("data-page").ok();
        }
        self.set_toolbar_active("page-view", self.page_view);
    }

    /// 开合「更多」菜单，同时收起其他浮层。
    fn toggle_more_menu(&mut self) {
        self.hide_export_menu();
        self.hide_copy_menu();
        self.hide_theme_menu();
        self.hide_layout_menu();
        if self.more_popup.has_attribute("hidden") {
            self.more_popup.remove_attribute("hidden").ok();
        } else {
            self.hide_more_menu();
        }
    }

    fn hide_more_menu(&mut self) {
        self.more_popup.set_attribute("hidden", "").ok();
    }

    /// 导出菜单项：Markdown / HTML 下载或调用浏览器打印为 PDF。
    fn run_export(&mut self, target: &str) {
        self.hide_export_menu();
        match target {
            "markdown" => self.download_file(),
            "html" => self.export_html_file(),
            "epub" => self.export_epub_file(),
            "pdf" => self.print_to_pdf(),
            "page-setup" => self.open_print_dialog(),
            "page-view" => self.toggle_page_view(),
            "spellcheck" => self.toggle_spellcheck(),
            _ => {}
        }
    }

    /// 把当前文档导出为独立 HTML 文件（内嵌样式，浏览器直接打开）。
    ///
    /// Mermaid 图是异步渲染的：先重建预览，等渲染结束后再取 DOM，
    /// 否则导出的是「正在渲染」占位符而不是图片。
    fn export_html_file(&mut self) {
        self.commit_tab();
        self.render_preview();
        let title = self
            .tabs
            .get(self.active_tab)
            .map(|tab| {
                tab.name
                    .strip_suffix(".md")
                    .unwrap_or(&tab.name)
                    .to_string()
            })
            .unwrap_or_else(|| "untitled".to_string());
        let preview = self.preview.clone();
        let root = self.root.clone();
        spawn_after_mermaid_settles(root, 8000, move || {
            normalize_preview_svgs(&preview);
            let html =
                crate::export::standalone_html_document(&clean_preview_html(&preview), &title);
            web_download(&format!("{title}.html"), &html, "text/html;charset=utf-8");
        });
        self.set_status("web_status_exported_html");
    }

    /// 把当前文档导出为 EPUB 电子书并下载（Web 端图片保留原地址）。
    ///
    /// Mermaid 是异步渲染的：先重建预览，等渲染结束后从 DOM 收集 SVG，
    /// 再交给 EPUB 渲染器内嵌（否则图会退化成源码）。
    #[cfg(feature = "export-epub")]
    fn export_epub_file(&mut self) {
        self.commit_tab();
        self.render_preview();
        let markdown = self.current_markdown();
        let title = self
            .tabs
            .get(self.active_tab)
            .map(|tab| {
                tab.name
                    .strip_suffix(".md")
                    .unwrap_or(&tab.name)
                    .to_string()
            })
            .unwrap_or_else(|| "untitled".to_string());
        let preview = self.preview.clone();
        let root = self.root.clone();
        spawn_after_mermaid_settles(root, 8000, move || {
            let mermaid = collect_preview_mermaid_svgs(&preview);
            let options = crate::export::ExportOptions {
                title: title.clone(),
                include_toc: false,
                base_dir: None,
            };
            let result =
                crate::export::epub::render_epub_bytes_with_mermaid(&markdown, &options, &mermaid);
            let status = match result {
                Ok(bytes) => {
                    web_download_bytes(&format!("{title}.epub"), &bytes, "application/epub+zip");
                    "web_status_exported_epub"
                }
                Err(_) => "web_status_import_failed",
            };
            APP.with(|cell| {
                if let Some(app) = cell.borrow().as_ref() {
                    app.borrow_mut().set_status(status);
                }
            });
        });
    }

    /// 未启用 EPUB feature 的构建：提示不支持。
    #[cfg(not(feature = "export-epub"))]
    fn export_epub_file(&mut self) {
        self.set_status("web_status_import_failed");
    }

    /// 调用浏览器打印（用户可在打印对话框里另存为 PDF），打印样式只保留正文。
    ///
    /// 同样要等 Mermaid 异步渲染完成，否则打印出的图是占位文字；
    /// 等待结束后再写 `data-print` 并调用 `window.print()`。
    fn print_to_pdf(&mut self) {
        self.commit_tab();
        self.cancel_overlays();
        self.render_preview();
        let preview = self.preview.clone();
        spawn_after_mermaid_settles(self.root.clone(), 8000, move || {
            normalize_preview_svgs(&preview);
            // 打印用独立容器承载纯正文，并注入与 HTML 导出一致的内嵌样式：
            // 应用本身是「固定视口 + 内部滚动」，直接在它上面打印容易被分页裁切。
            let doc = document();
            let Some(parent) = doc.body() else {
                return;
            };
            let style = element(&doc, "style", "");
            style.set_text_content(Some(crate::export::standalone_html_style()));
            let print_doc = element(&doc, "div", "md-doc");
            print_doc.set_id("print-doc");
            print_doc.set_inner_html(&clean_preview_html(&preview));
            let _ = parent.append_child(&style);
            let _ = parent.append_child(&print_doc);
            if let Some(window) = web_sys::window() {
                let _ = window.print();
            }
            let _ = parent.remove_child(&print_doc);
            let _ = parent.remove_child(&style);
        });
    }

    /// 按目标平台排版全文并写进剪贴板（text/html + text/plain 双分支）。
    fn copy_rich_html(&mut self, platform_id: &str) {
        let platform = crate::export::rich_text::RichPlatform::parse(platform_id);
        let markdown = self.current_markdown();
        use crate::export::rich_text::{format_size, render_rich_html_report};
        // 默认原样内嵌；只有渲染后总大小达到告警值且有图片时才弹确认框，
        // 未达到告警值不打断用户。
        #[allow(unused_mut)]
        let mut output = render_rich_html_report(&markdown, platform, None, false);
        #[cfg(feature = "web-image-optimize")]
        if output.stats.total_bytes > crate::export::rich_text::RICH_COPY_WARN_BYTES
            && output.stats.image_count > 0
        {
            let size = format_size(output.stats.total_bytes);
            let prompt = self.t_args("web_copy_rich_compress_prompt", &[("size", &size)]);
            let compress = web_sys::window()
                .and_then(|window| window.confirm_with_message(&prompt).ok())
                .unwrap_or(false);
            if compress {
                output = render_rich_html_report(&markdown, platform, None, true);
            }
        }
        let stats = &output.stats;
        clipboard_write_rich(&output.html, &markdown);
        let size = format_size(stats.total_bytes);
        let warning = stats.total_bytes > crate::export::rich_text::RICH_COPY_WARN_BYTES
            || stats.oversized_images > 0;
        let optimized = stats.optimized_images.to_string();
        let message = match (stats.optimized_images > 0, warning) {
            (true, true) => self.t_args(
                "web_status_copied_rich_optimized_large",
                &[("size", &size), ("optimized", &optimized)],
            ),
            (true, false) => self.t_args(
                "web_status_copied_rich_optimized",
                &[("size", &size), ("optimized", &optimized)],
            ),
            (false, true) => self.t_args("web_status_copied_rich_large", &[("size", &size)]),
            (false, false) => self.t_args("web_status_copied_rich", &[("size", &size)]),
        };
        self.set_status_message(&message);
        self.hide_copy_menu();
    }

    fn run_action(&mut self, action: &str) {
        match action {
            "mode-live" => self.set_mode(ViewMode::Live),
            "mode-source" => self.set_mode(ViewMode::Source),
            "mode-preview" => self.set_mode(ViewMode::Preview),
            "mode-split" => self.set_mode(ViewMode::Split),
            "open" => self.open_file(),
            "drafts" => self.toggle_draft_panel(),
            "download" => self.download_file(),
            "shortcuts" => self.toggle_shortcut_help(),
            "about" => self.toggle_about_dialog(),
            "focus" => self.toggle_focus_mode(),
            "typewriter" => self.toggle_typewriter_mode(),
            "quick-open" => self.open_quick_open(),
            "find" => self.open_find(false),
            "outline" => self.toggle_outline(),
            "new-tab" => self.new_tab(),
            "undo" | "redo" => {
                // 浏览器原生撤销栈：执行后同步 DOM 与草稿。
                let command = if action == "undo" { "undo" } else { "redo" };
                if exec_command(&document(), command, "") {
                    self.sync_from_editor();
                }
            }
            "bold" => self.format("bold", ""),
            "italic" => self.format("italic", ""),
            "code" => self.wrap_inline_code(),
            "link" => self.insert_link(),
            "heading" => self.cycle_heading(),
            "quote" => self.toggle_quote(),
            "list" => self.set_list_kind("bullet"),
            "task" => self.set_list_kind("task"),
            "rule" => self.insert_rule(),
            "table" => self.insert_table(),
            "insert-image" => self.insert_image_picker(),
            _ => {}
        }
    }

    fn set_mode(&mut self, mode: ViewMode) {
        if mode == self.mode {
            return;
        }
        self.hide_context_menu();
        self.commit_tab();
        let text = self.tabs[self.active_tab].markdown.clone();
        self.mode = mode;
        self.root
            .set_attribute("data-mode", mode.as_str())
            .expect("设置模式失败");
        if mode == ViewMode::Live {
            markdown::render_into(&self.editor, &text, true);
            let block = self.ensure_trailing_block();
            self.focus_block_end(&block);
        } else if matches!(mode, ViewMode::Preview | ViewMode::Split) {
            self.render_preview();
        }
        if mode == ViewMode::Split {
            self.sync_split_scroll();
        }
        self.update_mode_buttons();
        self.render_outline(&text);
    }

    /// 在实时与源码两种编辑模式之间切换，便于用快捷键来回核对 Markdown。
    fn toggle_source_mode(&mut self) {
        let next = if self.mode == ViewMode::Source {
            ViewMode::Live
        } else {
            ViewMode::Source
        };
        self.set_mode(next);
    }

    fn toggle_shortcut_help(&mut self) {
        let hidden = self.shortcut_dialog.has_attribute("hidden");
        if hidden {
            self.shortcut_dialog.remove_attribute("hidden").ok();
        } else {
            self.shortcut_dialog.set_attribute("hidden", "").ok();
        }
    }

    fn hide_shortcut_help(&self) {
        self.shortcut_dialog.set_attribute("hidden", "").ok();
    }

    /// 开合「关于」弹窗：展示项目说明与 GitHub 仓库链接。
    fn toggle_about_dialog(&mut self) {
        self.hide_context_menu();
        self.hide_draft_panel();
        self.hide_theme_menu();
        self.hide_layout_menu();
        self.hide_copy_menu();
        if self.about_dialog.has_attribute("hidden") {
            self.about_dialog.remove_attribute("hidden").ok();
        } else {
            self.hide_about_dialog();
        }
    }

    fn hide_about_dialog(&self) {
        self.about_dialog.set_attribute("hidden", "").ok();
    }

    // ---------- 快速打开 ----------

    /// 打开快速打开面板：列出当前 tab，按文件名模糊筛选。
    fn open_quick_open(&mut self) {
        self.open_quick_open_with("");
    }

    /// 带初始查询词打开快速打开面板（标签点击传入 `#标签`）。
    fn open_quick_open_with(&mut self, query: &str) {
        self.hide_context_menu();
        self.hide_draft_panel();
        self.quick_open.remove_attribute("hidden").ok();
        self.quick_open_input.set_value(query);
        self.render_quick_open_list();
        self.quick_open_input.focus().ok();
    }

    /// 快速打开的匹配分数：`#标签` 按 Front Matter 标签过滤，其余按文件名子序列匹配。
    fn quick_open_score(tab: &DocumentTab, query: &str) -> Option<usize> {
        if let Some(tag) = query.strip_prefix('#') {
            let tag = tag.trim().to_lowercase();
            let matched = crate::front_matter::document_tags(&tab.markdown)
                .iter()
                .any(|name| tag.is_empty() || name.to_lowercase().contains(&tag));
            return matched.then_some(0);
        }
        if query.is_empty() {
            return Some(0);
        }
        Self::fuzzy_match(&tab.name, query).map(|positions| {
            positions
                .last()
                .copied()
                .unwrap_or(0)
                .saturating_sub(positions.first().copied().unwrap_or(0))
        })
    }

    fn hide_quick_open(&self) {
        self.quick_open.set_attribute("hidden", "").ok();
    }

    /// 当前面板是否可见（供 Esc 分支判断）。
    fn quick_open_visible(&self) -> bool {
        !self.quick_open.has_attribute("hidden")
    }

    /// 把查询按字符子序列匹配文件名：大小写不敏感，命中字符高亮。
    fn fuzzy_match(name: &str, query: &str) -> Option<Vec<usize>> {
        let name_lower = name.to_lowercase();
        let query_lower = query.to_lowercase();
        let mut positions = Vec::new();
        let mut it = name_lower.char_indices();
        for q in query_lower.chars() {
            let found = loop {
                match it.next() {
                    Some((byte, ch)) if ch == q => break byte,
                    Some(_) => continue,
                    None => return None,
                }
            };
            positions.push(found);
        }
        Some(positions)
    }

    /// 渲染筛选后的 tab 列表（按匹配跨度排序，越紧凑越靠前）。
    fn render_quick_open_list(&self) {
        let query = self.quick_open_input.value();
        let query = query.trim();
        let mut matched: Vec<(usize, usize)> = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            if let Some(score) = Self::quick_open_score(tab, query) {
                matched.push((score, index));
            }
        }
        matched.sort_by_key(|(score, index)| (*score, *index));

        self.quick_open_list.set_text_content(None);
        if matched.is_empty() {
            let empty = document().create_element("div").expect("创建元素失败");
            empty.set_text_content(Some(&self.t("web_quick_open_empty")));
            self.quick_open_list.append_child(&empty).ok();
            return;
        }
        for (_, index) in matched {
            let button = document().create_element("button").expect("创建元素失败");
            button.set_attribute("type", "button").ok();
            button
                .set_attribute("data-quick-open-index", &index.to_string())
                .ok();
            button.set_text_content(Some(&self.tabs[index].name));
            self.quick_open_list.append_child(&button).ok();
        }
    }

    /// 打开筛选结果：索引是排序后的序号，映射回真实 tab。
    fn open_quick_open_hit(&mut self, ordered_index: usize) {
        let query = self.quick_open_input.value();
        let query = query.trim();
        let mut matched: Vec<(usize, usize)> = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            if let Some(score) = Self::quick_open_score(tab, query) {
                matched.push((score, index));
            }
        }
        matched.sort_by_key(|(score, index)| (*score, *index));
        let matched: Vec<usize> = matched.into_iter().map(|(_, index)| index).collect();
        let Some(&tab_index) = matched.get(ordered_index) else {
            return;
        };
        self.hide_quick_open();
        self.activate_tab(tab_index, true);
    }

    // ---------- 查找 / 替换 ----------

    /// 打开查找栏；`with_replace` 时同时聚焦替换框（Ctrl+H）。
    fn open_find(&mut self, with_replace: bool) {
        self.hide_context_menu();
        self.hide_draft_panel();
        self.find_bar.remove_attribute("hidden").ok();
        self.find_options = find::FindOptions {
            case_sensitive: self.find_case.checked(),
            whole_word: self.find_word.checked(),
        };
        self.recompute_find(false);
        if with_replace {
            self.replace_input.focus().ok();
            self.replace_input.select();
        } else {
            self.find_input.focus().ok();
            self.find_input.select();
        }
    }

    fn hide_find_bar(&self) {
        self.find_bar.set_attribute("hidden", "").ok();
    }

    fn find_visible(&self) -> bool {
        !self.find_bar.has_attribute("hidden")
    }

    /// 当前模式的查找文本与目标：源码模式用 textarea，其余用 DOM（编辑区或只读预览）。
    fn find_text(&self) -> (String, ContextTarget) {
        if matches!(self.mode, ViewMode::Source) {
            (self.source.value(), ContextTarget::Source)
        } else if self.mode == ViewMode::Preview {
            (
                dom::text_nodes(self.preview.as_ref())
                    .iter()
                    .map(text_of_node)
                    .collect::<String>(),
                ContextTarget::Live,
            )
        } else {
            (
                dom::text_nodes(self.editor.as_ref())
                    .iter()
                    .map(text_of_node)
                    .collect::<String>(),
                ContextTarget::Live,
            )
        }
    }

    /// 当前光标在查找文本中的 UTF-16 偏移。
    fn find_caret(&self) -> u32 {
        if self.mode == ViewMode::Source {
            self.source.selection_start().ok().flatten().unwrap_or(0)
        } else {
            dom::caret_offset(self.editor.as_ref()).unwrap_or(0) as u32
        }
    }

    /// 输入变化或模式切换后重算命中；`select` 为 true 时把当前命中滚入视野。
    fn recompute_find(&mut self, select: bool) {
        self.find_options = find::FindOptions {
            case_sensitive: self.find_case.checked(),
            whole_word: self.find_word.checked(),
        };
        let needle = self.find_input.value();
        let (text, _) = self.find_text();
        let caret = self.find_caret();
        self.find_matches = find::find_all(&text, &needle, self.find_options);
        self.find_current = find::next_index(&self.find_matches, caret, false).unwrap_or(0);
        self.update_find_count();
        if select {
            self.select_find_match();
        }
    }

    fn update_find_count(&self) {
        let label = if self.find_matches.is_empty() {
            if self.find_input.value().is_empty() {
                String::new()
            } else {
                self.t("web_find_none")
            }
        } else {
            format!("{}/{}", self.find_current + 1, self.find_matches.len())
        };
        self.find_count.set_text_content(Some(&label));
    }

    /// 把当前命中选中并滚动到视野；源码模式用 textarea selection，DOM 模式用 Range。
    fn select_find_match(&mut self) {
        let Some(m) = self.find_matches.get(self.find_current).copied() else {
            self.update_find_count();
            return;
        };
        if self.mode == ViewMode::Source {
            self.source.set_selection_range(m.start, m.end).ok();
            self.source.focus().ok();
        } else {
            dom::select_range(self.editor.as_ref(), m.start, m.end);
        }
        self.update_find_count();
    }

    /// 上一处 / 下一处：按当前命中索引循环推进，避免光标恰好停在命中末尾时重复选中同一处。
    fn find_step(&mut self, backwards: bool) {
        if !self.find_visible() || self.find_matches.is_empty() {
            return;
        }
        let len = self.find_matches.len();
        self.find_current = if backwards {
            (self.find_current + len - 1) % len
        } else {
            (self.find_current + 1) % len
        };
        self.select_find_match();
    }

    /// 工具栏查找栏按钮派发。
    fn run_find_action(&mut self, action: &str) {
        match action {
            "prev" => self.find_step(true),
            "next" => self.find_step(false),
            "replace" => self.replace_find(false),
            "replace-all" => self.replace_find(true),
            "close" => {
                self.hide_find_bar();
                self.editor.focus().ok();
            }
            _ => {}
        }
    }

    /// 替换当前命中或全部命中。
    fn replace_find(&mut self, all: bool) {
        if self.find_matches.is_empty() {
            return;
        }
        // 预览只读，不提供替换。
        if self.mode == ViewMode::Preview {
            self.set_status("web_find_readonly");
            return;
        }
        let replacement = self.replace_input.value();
        // 从后往前替换，避免前面的替换改变后面命中的偏移。
        let targets: Vec<find::Match> = if all {
            self.find_matches.clone()
        } else {
            self.find_matches
                .get(self.find_current)
                .copied()
                .into_iter()
                .collect()
        };
        if self.mode == ViewMode::Source {
            for m in targets.iter().rev() {
                self.replace_source_range(m.start, m.end, &replacement);
            }
        } else {
            let doc = document();
            for m in targets.iter().rev() {
                if let Some(range) = dom::range_for(self.editor.as_ref(), m.start, m.end) {
                    dom::replace_range(&range, &replacement, &doc);
                }
            }
            self.sync_from_editor();
        }
        // 替换后文本已变化，重新匹配；光标落在首个命中处。
        self.recompute_find(false);
        self.select_find_match();
    }

    fn update_mode_buttons(&self) {
        let active = format!("mode-{}", self.mode.as_str());
        if let Ok(nodes) = self.root.query_selector_all("[data-action^='mode-']") {
            for index in 0..nodes.length() {
                let Some(node) = nodes.get(index) else {
                    continue;
                };
                let Ok(el) = node.dyn_into::<Element>() else {
                    continue;
                };
                let is_active = attr(&el, "data-action") == active;
                el.class_list().toggle_with_force("active", is_active).ok();
            }
        }
    }

    fn current_markdown(&self) -> String {
        self.tabs
            .get(self.active_tab)
            .map(|tab| tab.markdown.clone())
            .unwrap_or_default()
    }

    fn toggle_outline(&mut self) {
        let hidden = self.root.get_attribute("data-outline").as_deref() == Some("hidden");
        let next = if hidden { "visible" } else { "hidden" };
        self.root
            .set_attribute("data-outline", next)
            .expect("设置大纲状态失败");
        if let Ok(Some(node)) = self.root.query_selector("[data-action='outline']")
            && let Ok(button) = node.dyn_into::<HtmlElement>()
        {
            button.class_list().toggle_with_force("active", hidden).ok();
        }
    }

    fn update_status(&mut self, markdown: &str) {
        let lines = if markdown.is_empty() {
            0
        } else {
            markdown.lines().count()
        };
        // 字数/字符数与桌面端共用 text_stats 口径，避免两端显示不一致。
        let chars = crate::text_stats::char_count(markdown);
        let words = crate::text_stats::word_count(markdown);
        self.lines
            .set_text_content(Some(&format!("{lines} {}", self.t("web_lines"))));
        self.chars
            .set_text_content(Some(&format!("{chars} {}", self.t("web_chars"))));
        self.words
            .set_text_content(Some(&format!("{words} {}", self.t("web_words"))));
        let name = self
            .tabs
            .get(self.active_tab)
            .map(|tab| tab.name.as_str())
            .unwrap_or("untitled.md");
        self.file_name.set_text_content(Some(name));
    }

    fn set_status(&mut self, key: &str) {
        let value = self.t(key);
        self.status.set_text_content(Some(&value));
    }

    /// 直接写入状态栏文案（带动态参数或体积统计的临时提示）。
    fn set_status_message(&mut self, message: &str) {
        self.status.set_text_content(Some(message));
    }

    /// 把当前视图内容写回所属 tab，并同步源码、状态与大纲。
    fn commit_tab(&mut self) {
        let markdown = if self.mode == ViewMode::Live {
            markdown::to_markdown(&self.editor)
        } else {
            self.source.value()
        };
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.markdown = markdown.clone();
        }
        if self.mode == ViewMode::Live {
            self.source.set_value(&markdown);
        }
        save_session(&self.tabs, self.active_tab);
        self.update_status(&markdown);
        self.render_outline(&markdown);
        // 输入后立刻刷新 tab 上的未保存标记。
        self.render_tabs();
    }

    fn on_editor_input(&mut self) {
        self.commit_tab();
        if self.typewriter_mode {
            self.center_caret_in_view();
        }
    }

    fn on_source_input(&mut self) {
        self.commit_tab();
        if matches!(self.mode, ViewMode::Preview | ViewMode::Split) {
            self.render_preview();
        }
    }

    fn sync_from_editor(&mut self) {
        self.commit_tab();
    }

    fn render_preview(&mut self) {
        let markdown = self.current_markdown();
        markdown::render_into(&self.preview, &markdown, false);
    }

    /// 打开一份文档：同名 tab 直接更新内容并重置为已保存状态。
    fn load_document(&mut self, name: &str, text: &str) {
        self.commit_tab();
        let existing = self.tabs.iter().position(|tab| tab.name == name);
        let index = if let Some(index) = existing {
            self.tabs[index] = DocumentTab::new(name.to_string(), text.to_string(), true);
            index
        } else {
            self.tabs
                .push(DocumentTab::new(name.to_string(), text.to_string(), true));
            self.tabs.len() - 1
        };
        self.activate_tab(index, false);
        self.set_status("web_status_loaded");
    }

    // ---------- 文档 tab ----------

    fn render_tabs(&self) {
        let doc = document();
        dom::clear(&self.tabs_bar);
        for (index, tab) in self.tabs.iter().enumerate() {
            let item = element(&doc, "div", "tab");
            set_attr(&item, "data-tab", &index.to_string());
            if index == self.active_tab {
                item.class_list().toggle_with_force("active", true).ok();
            }
            if tab.is_dirty() {
                item.class_list().toggle_with_force("dirty", true).ok();
            }
            let label = element(&doc, "span", "tab-label");
            label.set_text_content(Some(&tab.name));
            let close = element(&doc, "button", "tab-close");
            close.set_text_content(Some("×"));
            set_attr(&close, "title", &self.t("web_tab_close"));
            set_attr(&close, "data-action", "close-tab");
            append(&item, &label);
            append(&item, &close);
            append(self.tabs_bar.as_ref(), item.as_ref());
        }
        let new = element(&doc, "button", "tab-new");
        new.set_text_content(Some("+"));
        set_attr(&new, "title", &self.t("web_tab_new"));
        set_attr(&new, "data-action", "new-tab");
        append(self.tabs_bar.as_ref(), new.as_ref());
    }

    fn new_tab(&mut self) {
        self.commit_tab();
        let name = unique_untitled(&self.tabs);
        self.tabs.push(DocumentTab::new(name, String::new(), false));
        let index = self.tabs.len() - 1;
        self.activate_tab(index, false);
    }

    /// 请求关闭 tab；有未保存更改时先弹窗让用户选择。
    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        if index == self.active_tab {
            self.commit_tab();
        }
        if self.tabs[index].is_dirty() {
            self.pending_close = Some(index);
            self.close_dialog.remove_attribute("hidden").ok();
            return;
        }
        self.perform_close(index);
    }

    /// 真正移除 tab，最后一个 tab 关闭后回到空白未命名文档。
    fn perform_close(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            self.tabs[0] = DocumentTab::new("untitled.md".to_string(), String::new(), false);
            self.activate_tab(0, false);
            return;
        }
        self.tabs.remove(index);
        let next = if self.active_tab >= index {
            self.active_tab.saturating_sub(1)
        } else {
            self.active_tab
        };
        self.activate_tab(next, false);
    }

    /// 处理关闭确认对话框的选择。
    fn run_close_action(&mut self, action: &str) {
        let Some(index) = self.pending_close.take() else {
            return;
        };
        self.close_dialog.set_attribute("hidden", "").ok();
        match action {
            "cancel" => {}
            "draft" => {
                if let Some(tab) = self.tabs.get(index) {
                    save_draft(&tab.name, &tab.markdown);
                }
                self.set_status("web_draft_saved");
                self.perform_close(index);
            }
            "download" => {
                if let Some(tab) = self.tabs.get(index) {
                    web_download(&tab.name, &tab.markdown, "text/markdown;charset=utf-8");
                }
                self.set_status("web_status_saved");
                self.perform_close(index);
            }
            "discard" => self.perform_close(index),
            _ => {}
        }
    }

    // ---------- 浏览器草稿库 ----------

    fn toggle_draft_panel(&mut self) {
        if self.draft_panel.has_attribute("hidden") {
            self.render_drafts();
            self.draft_panel.remove_attribute("hidden").ok();
        } else {
            self.hide_draft_panel();
        }
    }

    fn hide_draft_panel(&mut self) {
        self.draft_panel.set_attribute("hidden", "").ok();
    }

    fn render_drafts(&mut self) {
        let doc = document();
        dom::clear(&self.draft_list);
        let drafts = load_drafts();
        if drafts.is_empty() {
            let empty = element(&doc, "div", "draft-empty");
            empty.set_text_content(Some(&self.t("web_drafts_empty")));
            append(self.draft_list.as_ref(), empty.as_ref());
            return;
        }
        for (index, draft) in drafts.iter().enumerate() {
            let row = element(&doc, "div", "draft-item");
            let label = element(&doc, "span", "draft-name");
            label.set_text_content(Some(&draft.name));
            let open = element(&doc, "button", "draft-open");
            open.set_text_content(Some(&self.t("web_draft_open")));
            set_attr(&open, "data-draft-action", "open");
            set_attr(&open, "data-draft-index", &index.to_string());
            let delete = element(&doc, "button", "draft-delete");
            delete.set_text_content(Some(&self.t("web_draft_delete")));
            set_attr(&delete, "data-draft-action", "delete");
            set_attr(&delete, "data-draft-index", &index.to_string());
            append(&row, &label);
            append(&row, &open);
            append(&row, &delete);
            append(self.draft_list.as_ref(), row.as_ref());
        }
    }

    fn run_draft_action(&mut self, action: &str, index: usize) {
        let drafts = load_drafts();
        let Some(draft) = drafts.get(index).cloned() else {
            return;
        };
        match action {
            "open" => {
                self.hide_draft_panel();
                self.load_document(&draft.name, &draft.markdown);
            }
            "delete" => {
                let mut drafts = drafts;
                drafts.remove(index);
                save_drafts(&drafts);
                self.render_drafts();
            }
            _ => {}
        }
    }

    /// 跟随双向链接 `[[页面名]]` 或块引用 `[[页面名#标题]]`：切换到匹配的已打开 tab，
    /// 带片段时再跳到对应标题。
    ///
    /// Web 没有工作区目录扫描能力，只能在已打开文档中查找；找不到时在状态栏提示。
    fn follow_wiki_link(&mut self, target: &str) {
        let (document, fragment) = crate::wiki_link::split_wiki_target(target);
        // `[[#标题]]`：文档部分是当前 tab。
        let index = if document.trim().is_empty() {
            Some(self.active_tab)
        } else {
            let normalized = crate::wiki_link::normalize_wiki_target(document);
            self.tabs
                .iter()
                .enumerate()
                .filter_map(|(index, tab)| {
                    crate::wiki_link::wiki_match_score(&normalized, &tab.name)
                        .map(|score| (score, index))
                })
                .min_by_key(|(score, _)| *score)
                .map(|(_, index)| index)
        };
        let Some(index) = index else {
            let message = self.t_args("web_status_wiki_not_found", &[("target", target)]);
            self.status.set_text_content(Some(&message));
            return;
        };
        self.activate_tab(index, true);
        if let Some(fragment) = fragment {
            // 与桌面一致：优先精确匹配标题文本。
            let markdown = self.tabs[index].markdown.clone();
            let wanted = fragment
                .trim()
                .trim_start_matches('#')
                .trim()
                .to_lowercase();
            if let Some(heading_index) = markdown::headings(&markdown)
                .iter()
                .position(|heading| heading.text.trim().to_lowercase() == wanted)
            {
                self.goto_outline(heading_index);
            }
        }
    }

    fn activate_tab(&mut self, index: usize, commit: bool) {
        if index >= self.tabs.len() {
            return;
        }
        if commit {
            self.commit_tab();
        }
        self.active_tab = index;
        let text = self.tabs[index].markdown.clone();
        self.source.set_value(&text);
        markdown::render_into(&self.editor, &text, true);
        let block = self.ensure_trailing_block();
        if self.mode == ViewMode::Live {
            self.focus_block_end(&block);
        }
        if matches!(self.mode, ViewMode::Preview | ViewMode::Split) {
            self.render_preview();
        }
        save_session(&self.tabs, self.active_tab);
        self.render_tabs();
        self.update_status(&text);
        self.render_outline(&text);
    }

    // ---------- 标题大纲 ----------

    fn render_outline(&mut self, markdown: &str) {
        let items = markdown::headings(markdown);
        let doc = document();
        dom::clear(&self.outline);
        // 标签行放在大纲顶部：点击后按标签过滤快速打开面板。
        let tags = crate::front_matter::document_tags(markdown);
        if !tags.is_empty() {
            let row = element(&doc, "div", "outline-tags");
            for tag in &tags {
                let chip = element(&doc, "button", "outline-tag");
                set_attr(&chip, "data-tag", tag);
                chip.set_text_content(Some(&format!("#{tag}")));
                append(&row, &chip);
            }
            append(self.outline.as_ref(), row.as_ref());
        }
        if items.is_empty() {
            let empty = element(&doc, "div", "outline-empty");
            empty.set_text_content(Some(&self.t("web_outline_empty")));
            append(self.outline.as_ref(), empty.as_ref());
            return;
        }
        for (index, item) in items.iter().enumerate() {
            let button = element(&doc, "button", "outline-item");
            set_attr(&button, "data-outline-index", &index.to_string());
            set_attr(&button, "data-level", &item.level.to_string());
            let indent = 8 + (item.level.saturating_sub(1) as u32) * 12;
            button
                .style()
                .set_property("padding-left", &format!("{indent}px"))
                .ok();
            button.set_text_content(Some(&item.text));
            append(self.outline.as_ref(), button.as_ref());
        }
    }

    fn set_outline_active(&self, index: usize) {
        if let Ok(nodes) = self.outline.query_selector_all(".outline-item") {
            for item in 0..nodes.length() {
                let Some(node) = nodes.get(item) else {
                    continue;
                };
                if let Ok(el) = node.dyn_into::<Element>() {
                    el.class_list()
                        .toggle_with_force("active", item == index as u32)
                        .ok();
                }
            }
        }
    }

    fn goto_outline(&mut self, index: usize) {
        self.set_outline_active(index);
        match self.mode {
            ViewMode::Live => {
                if let Some(block) = nth_heading(&self.editor, index) {
                    let top = (block.offset_top() - 32).max(0);
                    self.editor.set_scroll_top(top);
                    focus_block(&block);
                    set_caret(&block, 0);
                }
            }
            ViewMode::Preview => {
                if let Some(block) = nth_heading(&self.preview, index) {
                    let top = (block.offset_top() - 32).max(0);
                    self.preview.set_scroll_top(top);
                }
            }
            ViewMode::Source | ViewMode::Split => {
                let text = self.current_markdown();
                let line = heading_line(&text, index).unwrap_or(0);
                let offset = text
                    .lines()
                    .take(line)
                    .map(|value| value.encode_utf16().count() + 1)
                    .sum::<usize>();
                let _ = self
                    .source
                    .set_selection_range(offset as u32, offset as u32);
                self.source.focus().ok();
                if self.mode == ViewMode::Split
                    && let Some(block) = nth_heading(&self.preview, index)
                {
                    let top = (block.offset_top() - 32).max(0);
                    self.preview.set_scroll_top(top);
                }
            }
        }
    }

    fn update_outline_active(&self, root: &HtmlElement) {
        if self.mode == ViewMode::Source {
            return;
        }
        let Ok(nodes) = root.query_selector_all("[data-block='heading']") else {
            return;
        };
        let scroll = root.scroll_top();
        let mut active = 0usize;
        for index in 0..nodes.length() {
            let Some(node) = nodes.get(index) else {
                continue;
            };
            if let Ok(el) = node.dyn_into::<HtmlElement>()
                && el.offset_top() <= scroll + 32
            {
                active = index as usize;
            }
        }
        self.set_outline_active(active);
    }

    // ---------- 编辑交互 ----------

    fn current_block(&self) -> Option<HtmlElement> {
        let doc = document();
        let selected = selected_range(&doc)
            .and_then(|range| range.start_container().ok())
            .and_then(|node| closest_block(&node))
            .filter(|block| self.editor.contains(Some(block)));
        if selected.is_some() {
            return selected;
        }
        self.editor
            .last_element_child()
            .and_then(|el| el.dyn_into::<HtmlElement>().ok())
            .filter(|el| {
                !attr(el, "data-block").is_empty()
                    && el.get_attribute("contenteditable").as_deref() == Some("true")
            })
    }

    fn ensure_trailing_block(&mut self) -> HtmlElement {
        let last = self
            .editor
            .last_element_child()
            .and_then(|el| el.dyn_into::<HtmlElement>().ok())
            .filter(|el| {
                !attr(el, "data-block").is_empty()
                    && el.get_attribute("contenteditable").as_deref() == Some("true")
            });
        if let Some(block) = last {
            return block;
        }
        let block = new_block(&document(), "p", "paragraph");
        append(self.editor.as_ref(), block.as_ref());
        block
    }

    /// 把光标放到可编辑块的末尾；新建文档和点击空白正文时使用。
    fn focus_block_end(&self, block: &HtmlElement) {
        let offset = utf16_len(&Self::editable_text(block));
        focus_block(block);
        set_caret(block, offset);
    }

    fn editable_text(block: &Element) -> String {
        let mut out = String::new();
        for node in dom::text_nodes(block) {
            let in_check = node
                .parent_element()
                .and_then(|parent| parent.closest(".md-check").ok().flatten())
                .is_some();
            if !in_check {
                out.push_str(&strip_caret_pad(&node.text_content().unwrap_or_default()));
            }
        }
        out
    }

    fn set_block_text(block: &Element, value: &str) {
        let doc = document();
        dom::clear(block);
        let checked = match attr(block, "data-checked").as_str() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        };
        if checked.is_some() {
            let check = element(&doc, "span", "md-check");
            check.set_content_editable("false");
            append(block, check.as_ref());
        }
        // 空文本节点在 flex 列表块里不产生行盒，光标会被算到圆点/勾选框之前。
        // 补一个零宽空格占位撑出光标行盒；占位符在读写文本时统一剔除。
        let content = if value.is_empty() {
            CARET_PAD.to_string()
        } else {
            value.to_string()
        };
        append(block, text(&doc, &content).as_ref());
    }

    fn ensure_check_mark(block: &Element) {
        let doc = document();
        let existing = block.query_selector(".md-check").ok().flatten();
        let _ = existing.unwrap_or_else(|| {
            let mark = element(&doc, "span", "md-check");
            mark.set_content_editable("false");
            if let Some(first) = block.first_child() {
                let _ = block.insert_before(&mark, Some(&first));
            } else {
                append(block, mark.as_ref());
            }
            mark.into()
        });
    }

    fn toggle_task(&mut self, block: &HtmlElement) {
        if attr(block, "data-block") != "list" {
            return;
        }
        let checked = attr(block, "data-checked") != "1";
        set_attr(block, "data-checked", if checked { "1" } else { "0" });
        Self::ensure_check_mark(block);
        self.sync_from_editor();
    }

    fn apply_markdown_shortcuts(&mut self) {
        let Some(block) = self.current_block() else {
            return;
        };
        // 段落、标题、引用、列表都可被快捷前缀转换；任务项里输入 `* ` 也应能切回普通列表。
        // 只有代码块、表格、分隔线等非文本块不参与。
        if matches!(
            attr(&block, "data-block").as_str(),
            "code" | "table" | "rule" | "outline" | ""
        ) {
            return;
        }
        let value = Self::editable_text(&block);
        // 有序列表支持任意起始号（与桌面 `detect_block_shortcut` 一致），如 `3. `。
        let ordered = crate::markdown_input::ordered_list_prefix(&value);
        let (prefix, transform): (&str, &str) = if let Some((prefix_len, _)) = ordered {
            (&value[..prefix_len], "ordered")
        } else {
            [
                ("###### ", "heading6"),
                ("##### ", "heading5"),
                ("#### ", "heading4"),
                ("### ", "heading3"),
                ("## ", "heading2"),
                ("# ", "heading1"),
                ("- [x] ", "task-done"),
                ("- [ ] ", "task"),
                ("> ", "quote"),
                ("- ", "bullet"),
                ("* ", "bullet"),
                ("+ ", "bullet"),
                ("```", "code"),
            ]
            .into_iter()
            .find(|(prefix, _)| value.starts_with(prefix))
            .unwrap_or(("", ""))
        };
        if transform.is_empty() {
            return;
        }

        let rest = &value[prefix.len()..];
        match transform {
            "heading1" | "heading2" | "heading3" | "heading4" | "heading5" | "heading6" => {
                let level = transform
                    .trim_start_matches("heading")
                    .parse::<u8>()
                    .unwrap_or(1);
                let heading = convert_tag(&block, &format!("h{level}"), "heading");
                set_attr(&heading, "data-level", &level.to_string());
                Self::set_block_text(&heading, rest);
                set_caret(&heading, 0);
                focus_block(&heading);
            }
            "quote" => {
                // 统一转成段落，避免从任务项/标题转换时残留 list 语义或勾选框。
                let quote = convert_tag(&block, "p", "paragraph");
                set_attr(&quote, "data-quote", "1");
                Self::set_block_text(&quote, rest);
                set_caret(&quote, 0);
                focus_block(&quote);
            }
            "bullet" | "ordered" | "task" | "task-done" => {
                let list = convert_tag(&block, "div", "list");
                set_attr(
                    &list,
                    "data-list",
                    if transform == "ordered" {
                        "ordered"
                    } else {
                        "bullet"
                    },
                );
                set_attr(&list, "data-indent", "0");
                if transform == "task" || transform == "task-done" {
                    // 只有任务列表才加勾选框；无序（*/-/+）与有序列表都不能带 md-check。
                    let checked = transform == "task-done";
                    set_attr(&list, "data-checked", if checked { "1" } else { "0" });
                    Self::ensure_check_mark(&list);
                } else {
                    // 有序列表补起始序号；无序列表清掉可能从任务项继承来的序号。
                    if transform == "ordered" {
                        let start = ordered.map(|(_, start)| start).unwrap_or(1);
                        set_attr(&list, "data-number", &start.to_string());
                    } else {
                        let _ = list.remove_attribute("data-number");
                    }
                    let _ = list.remove_attribute("data-checked");
                    if let Some(check) = list.query_selector(".md-check").ok().flatten() {
                        let _ = list.remove_child(&check);
                    }
                }
                Self::set_block_text(&list, rest);
                set_caret(&list, 0);
                focus_block(&list);
            }
            "code" => {
                let doc = document();
                let code_block = new_block(&doc, "pre", "code");
                set_attr(&code_block, "data-lang", rest.trim());
                let code = element(&doc, "code", "");
                code.set_content_editable("true");
                append(&code_block, code.as_ref());
                replace_block(&block, &code_block);
                // 输入 ```mermaid 时立刻把新块升级成预览 + 折叠源码结构。
                markdown::refresh_mermaid_block(&code_block);
                set_caret(&code, 0);
                focus_block(&code);
            }
            _ => {}
        }
    }

    fn on_editor_keydown(&mut self, key: &KeyboardEvent) {
        let ctrl = key.ctrl_key() || key.meta_key();
        let shift = key.shift_key();
        let lower = key.key().to_ascii_lowercase();
        // 格式类：Ctrl/Cmd + B/I/K/U/` 与 Ctrl/Cmd+Shift+X。
        // 浏览器占用了 Ctrl+N/W/T/S 等，这里只挑不会与浏览器快捷键冲突的组合。
        if ctrl && !shift {
            match lower.as_str() {
                "b" => {
                    key.prevent_default();
                    self.format("bold", "");
                    return;
                }
                "i" => {
                    key.prevent_default();
                    self.format("italic", "");
                    return;
                }
                "k" => {
                    key.prevent_default();
                    self.insert_link();
                    return;
                }
                "u" => {
                    key.prevent_default();
                    self.format("underline", "");
                    return;
                }
                "`" => {
                    key.prevent_default();
                    self.wrap_inline_code();
                    return;
                }
                _ => {}
            }
        }
        if ctrl && shift {
            match lower.as_str() {
                "x" => {
                    key.prevent_default();
                    self.format("strikeThrough", "");
                    return;
                }
                "7" => {
                    key.prevent_default();
                    self.set_list_kind("ordered");
                    return;
                }
                "8" => {
                    key.prevent_default();
                    self.set_list_kind("bullet");
                    return;
                }
                "9" => {
                    key.prevent_default();
                    self.set_list_kind("task");
                    return;
                }
                "q" => {
                    key.prevent_default();
                    self.toggle_quote();
                    return;
                }
                "h" => {
                    key.prevent_default();
                    self.insert_rule();
                    return;
                }
                "e" => {
                    key.prevent_default();
                    self.insert_code_block();
                    return;
                }
                _ => {}
            }
        }
        // 标题与正文用 Alt+数字，避开浏览器用 Ctrl+数字切换标签页的行为。
        if key.alt_key()
            && !ctrl
            && !shift
            && let Some(digit) = key.key().chars().next().filter(|c| c.is_ascii_digit())
        {
            key.prevent_default();
            if self.mode == ViewMode::Live {
                match digit {
                    '0' => {
                        self.convert_current("p", "paragraph", &[]);
                    }
                    '1'..='6' => {
                        let level = digit as u8 - b'0';
                        self.convert_current(
                            &format!("h{level}"),
                            "heading",
                            &[("data-level", &level.to_string())],
                        );
                    }
                    _ => {}
                }
            }
            return;
        }

        match key.key().as_str() {
            "Enter" if !key.shift_key() => {
                // 紧跟在表格后面的管道行按回车时并入表格（与桌面行为一致）。
                if self.try_extend_table_from_typed_row() || self.split_block() {
                    key.prevent_default();
                }
            }
            "Tab" => {
                key.prevent_default();
                // 表格内 Tab / Shift+Tab 在单元格间移动（与桌面一致），其余块仍是缩进。
                if !self.move_table_cell_focus(key.shift_key()) {
                    self.indent_block(key.shift_key());
                }
            }
            "Backspace" if self.merge_with_previous() => key.prevent_default(),
            _ => {}
        }
    }

    /// 成对符号自动补全：返回 `true` 表示已处理（应阻止浏览器默认插入）。
    fn apply_auto_pair(&mut self, typed: &str) -> bool {
        use crate::auto_pair::PairAction;

        if self.mode != ViewMode::Live || self.suppress_pairing {
            return false;
        }
        let Some(range) = dom::selected_range(&document()) else {
            return false;
        };
        let selected_text = if range.collapsed() {
            None
        } else {
            range.to_string().as_string()
        };
        let Some(container) = range.start_container().ok() else {
            return false;
        };
        let Some(block) = dom::closest_block(&container) else {
            return false;
        };
        let text = Self::editable_text(&block);
        let offset = dom::caret_offset(&block).unwrap_or(0);
        let next = next_utf16_char(&text, offset);
        let Some(action) = crate::auto_pair::decide(typed, selected_text.as_deref(), next) else {
            return false;
        };
        match action {
            PairAction::SkipOver => set_web_caret_relative(1, 1),
            PairAction::InsertPair { close } => {
                self.suppress_pairing = true;
                exec_command(&document(), "insertText", &format!("{typed}{close}"));
                self.suppress_pairing = false;
                let back = close.len_utf16() as i64;
                set_web_caret_relative(-back, -back);
            }
            PairAction::Wrap { close } => {
                let selected = selected_text.unwrap_or_default();
                let selected_len = selected.encode_utf16().count() as i64;
                self.suppress_pairing = true;
                exec_command(
                    &document(),
                    "insertText",
                    &format!("{typed}{selected}{close}"),
                );
                self.suppress_pairing = false;
                let back = close.len_utf16() as i64;
                set_web_caret_relative(-(back + selected_len), -back);
            }
        }
        self.sync_from_editor();
        true
    }

    fn format(&mut self, command: &str, value: &str) {
        if self.mode != ViewMode::Live {
            return;
        }
        if exec_command(&document(), command, value) {
            self.sync_from_editor();
        }
    }

    /// 行内代码：有选区时把选中的文字包进 <code>，没有选区时插入空 code 供输入。
    /// 用 DOM Range 直接包裹选区，避免 execCommand("insertHTML") 丢掉选中文字。
    fn wrap_inline_code(&mut self) {
        if self.mode != ViewMode::Live {
            return;
        }
        let doc = document();
        let Some(view) = doc.default_view() else {
            return;
        };
        let Some(selection) = view.get_selection().ok().flatten() else {
            return;
        };
        let Ok(range) = selection.get_range_at(0) else {
            return;
        };
        let selected = range.to_string().as_string().unwrap_or_default();
        let code = element(&doc, "code", "md-code");
        code.set_text_content(Some(&selected));
        let _ = range.delete_contents();
        let _ = range.insert_node(&code);
        // 光标放到 code 文本末尾，便于接着输入。
        set_caret(code.as_ref(), selected.encode_utf16().count());
        self.sync_from_editor();
    }

    fn insert_link(&mut self) {
        if self.mode != ViewMode::Live {
            return;
        }
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(Some(url)) =
            window.prompt_with_message_and_default(&self.t("web_link_prompt"), "https://")
        else {
            return;
        };
        let url = url.trim().to_string();
        if !url.is_empty() {
            self.format("createLink", &url);
        }
    }

    fn convert_current(
        &mut self,
        tag: &str,
        kind: &str,
        extra: &[(&str, &str)],
    ) -> Option<HtmlElement> {
        let block = self.current_block()?;
        let next = convert_tag(&block, tag, kind);
        for (name, value) in extra {
            set_attr(&next, name, value);
        }
        set_caret(&next, caret_offset(&next).unwrap_or(0));
        focus_block(&next);
        self.sync_from_editor();
        Some(next)
    }

    fn cycle_heading(&mut self) {
        let Some(block) = self.current_block() else {
            return;
        };
        let next = if attr(&block, "data-block") == "heading" {
            let level = attr(&block, "data-level").parse::<u8>().unwrap_or(1);
            if level < 6 { level + 1 } else { 0 }
        } else {
            1
        };
        if next == 0 {
            self.convert_current("p", "paragraph", &[]);
        } else {
            self.convert_current(
                &format!("h{next}"),
                "heading",
                &[("data-level", &next.to_string())],
            );
        }
    }

    fn toggle_quote(&mut self) {
        let Some(block) = self.current_block() else {
            return;
        };
        let quoted = attr(&block, "data-quote") != "0" && !attr(&block, "data-quote").is_empty();
        if quoted {
            let _ = block.remove_attribute("data-quote");
        } else {
            set_attr(&block, "data-quote", "1");
        }
        self.sync_from_editor();
    }

    fn set_list_kind(&mut self, kind: &str) {
        let list = self
            .convert_current("div", "list", &[("data-indent", "0")])
            .unwrap_or_else(|| {
                let block = new_block(&document(), "div", "list");
                append(self.editor.as_ref(), block.as_ref());
                block
            });
        set_attr(
            &list,
            "data-list",
            if kind == "task" { "bullet" } else { kind },
        );
        if kind == "task" {
            set_attr(&list, "data-checked", "0");
            Self::ensure_check_mark(&list);
        } else {
            let _ = list.remove_attribute("data-checked");
            if let Some(check) = list.query_selector(".md-check").ok().flatten() {
                let _ = list.remove_child(&check);
            }
        }
        self.sync_from_editor();
    }

    fn insert_rule(&mut self) {
        let Some(block) = self.current_block() else {
            return;
        };
        let rule = new_block(&document(), "hr", "rule");
        rule.set_content_editable("false");
        insert_after(&block, &rule);
        let paragraph = new_block(&document(), "p", "paragraph");
        insert_after(&rule, &paragraph);
        focus_block(&paragraph);
        self.sync_from_editor();
    }

    /// 在当前块后插入一个空代码块并把光标放进 code 元素。
    fn insert_code_block(&mut self) {
        if self.mode != ViewMode::Live {
            return;
        }
        let Some(block) = self.current_block() else {
            return;
        };
        let doc = document();
        let code_block = new_block(&doc, "pre", "code");
        code_block.set_class_name("md-block md-code-block");
        set_attr(&code_block, "data-lang", "");
        let code = element(&doc, "code", "");
        code.set_content_editable("true");
        append(&code_block, code.as_ref());
        insert_after(&block, &code_block);
        focus_block(&code);
        set_caret(&code, 0);
        self.sync_from_editor();
    }

    /// 请求插入表格：先弹出行列设置对话框，确认后再按目标区域插入。
    fn request_table(&mut self, target: ContextTarget) {
        self.table_target = target;
        self.table_rows.set_value("2");
        self.table_cols.set_value("2");
        self.table_dialog.remove_attribute("hidden").ok();
        self.table_rows.focus().ok();
        // 默认先全选行数，用户直接输入即可替换，避免拼成 23 之类的越界值。
        self.table_rows.select();
    }

    fn hide_table_dialog(&mut self) {
        self.table_dialog.set_attribute("hidden", "").ok();
    }

    fn run_table_action(&mut self, action: &str) {
        if action == "cancel" {
            self.hide_table_dialog();
            return;
        }
        if action != "confirm" {
            return;
        }
        // 非法或越界输入回退到默认值 2，保证点确认一定能插入，且不会误插入超大表格。
        let parse_size = |input: &HtmlInputElement| -> usize {
            input
                .value()
                .parse::<usize>()
                .ok()
                .filter(|value| (1..=20).contains(value))
                .unwrap_or(2)
        };
        let rows = parse_size(&self.table_rows);
        let cols = parse_size(&self.table_cols);
        self.table_rows.set_value(&rows.to_string());
        self.table_cols.set_value(&cols.to_string());
        self.hide_table_dialog();
        let markdown = table_markdown(rows, cols);
        if self.table_target == ContextTarget::Source {
            let (start, end) = self.source_range();
            self.replace_source_range(start, end, &markdown);
        } else {
            self.insert_table_markdown(&markdown);
        }
    }

    /// 在所见即所得编辑区当前块之后插入表格，并聚焦第一个单元格。
    fn insert_table_markdown(&mut self, markdown: &str) {
        let Some(block) = self.current_block() else {
            return;
        };
        for table in markdown::render(markdown, true) {
            insert_after(&block, &table);
            if let Some(cell) = table
                .query_selector("td")
                .ok()
                .flatten()
                .and_then(|el| el.dyn_into::<HtmlElement>().ok())
            {
                cell.set_content_editable("true");
                focus_block(&cell);
                set_caret(&cell, 0);
            }
        }
        self.ensure_trailing_block();
        self.sync_from_editor();
    }

    fn insert_table(&mut self) {
        self.request_table(ContextTarget::Live);
    }

    /// 工具栏「插入图片」：弹出文件选择器，把选中的图片以内联 data URI 插入。
    fn insert_image_picker(&mut self) {
        let app = APP.with(|cell| cell.borrow().clone());
        let Some(app) = app else {
            return;
        };
        wasm_bindgen_futures::spawn_local(async move {
            let images = web_image_picker().await;
            if images.is_empty() {
                return;
            }
            let mut inserted = 0;
            for (name, url) in images {
                if app.borrow_mut().insert_inline_image(&name, &url) {
                    inserted += 1;
                }
            }
            if inserted > 0 {
                app.borrow_mut().set_status("web_status_image_inserted");
            }
        });
    }

    /// 把拖入的图片以内联 data URI 形式插入当前文档：所见即所得模式插入图片块，
    /// 源码模式插入到光标处。返回是否真正插入。
    fn insert_inline_image(&mut self, name: &str, data_url: &str) -> bool {
        // 文件名里的 `]`、`)`、`\` 会破坏 Markdown 图片语法，转义掉。
        let safe_name = name.replace(['\\', ']', '['], "").replace(')', "\\)");
        let markdown = format!("![{safe_name}]({data_url})");
        match self.mode {
            ViewMode::Source => {
                let (start, end) = self.source_range();
                self.replace_source_range(start, end, &markdown);
                true
            }
            _ => {
                let Some(block) = self.current_block() else {
                    return false;
                };
                for image_block in markdown::render(&markdown, true) {
                    insert_after(&block, &image_block);
                }
                self.ensure_trailing_block();
                self.sync_from_editor();
                true
            }
        }
    }

    /// 在所见即所得编辑区对光标所在的表格增删行列；操作后同步回 Markdown。
    fn edit_table(&mut self, action: &str) {
        // 右键时保存了选区，先恢复它才能定位到被右击的单元格。
        self.restore_live_selection();
        let Some(range) = dom::selected_range(&document()) else {
            return;
        };
        let Some(ctx) = dom::table_cell_context(&range) else {
            return;
        };
        let doc = document();

        // 判断当前行是否为表头行（含 th 的行）。
        let is_head_row = ctx
            .row
            .query_selector_all("th")
            .map(|list| list.length() > 0)
            .unwrap_or(false);

        match action {
            "row-above" | "row-below" => {
                let row = make_table_row(&doc, &ctx.body, ctx.column);
                let before = action == "row-above";
                if before {
                    ctx.body.insert_before(&row, Some(&ctx.row)).ok();
                } else {
                    let next = ctx.row.next_sibling();
                    ctx.body.insert_before(&row, next.as_ref()).ok();
                }
                focus_first_cell(&self.editor, &row);
            }
            "col-left" | "col-right" => {
                let left = action == "col-left";
                // 每行独立插入一个单元格；表头行插 th（继承相邻列对齐），数据行插 td。
                let mut rows = Vec::new();
                let mut node = ctx.body.first_child();
                while let Some(current) = node {
                    if let Some(row_el) = current.dyn_ref::<Element>()
                        && row_el.tag_name() == "TR"
                    {
                        rows.push(row_el.clone());
                    }
                    node = current.next_sibling();
                }
                for row_el in &rows {
                    let head = row_el
                        .query_selector_all("th")
                        .map(|list| list.length() > 0)
                        .unwrap_or(false);
                    let tag = if head { "th" } else { "td" };
                    let cell = dom::element(&doc, tag, "");
                    cell.set_content_editable("true");
                    dom::append(&cell, &dom::text(&doc, ""));
                    if head {
                        // 从相邻表头单元格继承对齐（优先左侧，无则取右侧）。
                        let cells: Vec<_> = dom::element_children(row_el)
                            .into_iter()
                            .filter(|el| el.tag_name() == "TH")
                            .collect();
                        let align = if left {
                            cells
                                .get(ctx.column.saturating_sub(1))
                                .map(|el| dom::attr(el, "data-align"))
                                .filter(|value| !value.is_empty())
                                .or_else(|| {
                                    cells.get(ctx.column).map(|el| dom::attr(el, "data-align"))
                                })
                        } else {
                            cells
                                .get(ctx.column)
                                .map(|el| dom::attr(el, "data-align"))
                                .filter(|value| !value.is_empty())
                                .or_else(|| {
                                    cells
                                        .get(ctx.column.saturating_add(1))
                                        .map(|el| dom::attr(el, "data-align"))
                                })
                        };
                        if let Some(value) = align {
                            dom::set_attr(&cell, "data-align", &value);
                        }
                    }
                    // 在目标列索引的单元格前/后插入；越界时退化为追加到行尾。
                    let anchor = nth_cell(row_el, ctx.column + if left { 0 } else { 1 });
                    let anchor_node: Option<&Node> = anchor.as_ref().map(|el| el.as_ref());
                    row_el.insert_before(&cell, anchor_node).ok();
                }
                // 聚焦新增列中当前行的单元格。
                let new_col = ctx.column + if left { 0 } else { 1 };
                if let Some(cell) = nth_cell(&ctx.row, new_col) {
                    focus_cell(&self.editor, &cell);
                }
            }
            "row-delete" => {
                // 表头行不可删（Markdown 表格必须保留表头），至少留一行数据行。
                let data_rows = count_rows(&ctx.body) - 1;
                if !is_head_row && data_rows > 1 {
                    ctx.row.remove();
                }
                keep_focus_near(&self.editor, &ctx.body, ctx.row_index, ctx.column);
            }
            "col-delete" => {
                if count_columns(&ctx.body) > 1 {
                    let mut node = ctx.body.first_child();
                    while let Some(current) = node {
                        let next = current.next_sibling();
                        if let Some(row_el) = current.dyn_ref::<Element>()
                            && row_el.tag_name() == "TR"
                            && let Some(cell) = nth_cell(row_el, ctx.column)
                        {
                            cell.remove();
                        }
                        node = next;
                    }
                }
                keep_focus_near(&self.editor, &ctx.body, ctx.row_index, ctx.column);
            }
            "table-delete" => {
                if let Some(block) = dom::closest_block(&ctx.body)
                    && block.get_attribute("data-block").as_deref() == Some("table")
                {
                    block.remove();
                    self.ensure_trailing_block();
                    self.editor.focus().ok();
                }
            }
            "align-left" | "align-center" | "align-right" => {
                // 列对齐写在表头单元格的 data-align 上，序列化时分隔行据此生成。
                let first_row = dom::element_children(&ctx.body)
                    .into_iter()
                    .find(|el| el.tag_name() == "TR");
                if let Some(row) = first_row {
                    for cell in dom::element_children(&row) {
                        if cell.tag_name() != "TH" {
                            continue;
                        }
                        if action == "align-left" {
                            // 与桌面「左对齐」一致：无标记即默认左对齐。
                            let _ = cell.remove_attribute("data-align");
                        } else {
                            let value = if action == "align-center" {
                                "center"
                            } else {
                                "right"
                            };
                            set_attr(&cell, "data-align", value);
                        }
                    }
                }
            }
            _ => return,
        }
        self.sync_from_editor();
    }

    /// 表格之后输入 `| a | b |` 并回车：把该行并入上一张表格。
    ///
    /// 列数按表头补齐或截断，单元格内 `\|` 还原为字面竖线；返回 `true` 表示已处理。
    fn try_extend_table_from_typed_row(&mut self) -> bool {
        let Some(block) = self.current_block() else {
            return false;
        };
        if attr(&block, "data-block") != "paragraph" {
            return false;
        }
        let Some(cells) = crate::markdown_input::parse_pipe_row(&Self::editable_text(&block))
        else {
            return false;
        };
        // 排除分隔行：它属于建表语法，不应作为数据行并入。
        if crate::markdown_input::is_table_divider_row(&cells) {
            return false;
        }
        let Some(previous) = previous_block(&self.editor, &block) else {
            return false;
        };
        if attr(&previous, "data-block") != "table" {
            return false;
        }
        let Some(body) = previous.query_selector("tbody").ok().flatten() else {
            return false;
        };
        let columns = count_columns(&body);
        if columns == 0 {
            return false;
        }
        let doc = document();
        let row = dom::element(&doc, "tr", "");
        for column in 0..columns {
            let cell = dom::element(&doc, "td", "");
            cell.set_content_editable("true");
            let value = cells.get(column).map(String::as_str).unwrap_or("");
            dom::append(&cell, &dom::text(&doc, value));
            dom::append(&row, &cell);
        }
        dom::append(&body, &row);
        // 并入后删掉临时行，并保证表格下方仍有可继续输入的段落。
        block.remove();
        self.ensure_trailing_block();
        if let Some(first) = nth_cell(&row, 0) {
            focus_cell(&self.editor, &first);
        }
        self.sync_from_editor();
        true
    }

    /// 回车分块：返回 `true` 表示事件已被处理，需要阻止默认行为。
    fn split_block(&mut self) -> bool {
        let Some(block) = self.current_block() else {
            return false;
        };
        let kind = attr(&block, "data-block");
        if matches!(kind.as_str(), "code" | "table" | "rule" | "front-matter") {
            return false;
        }
        let value = Self::editable_text(&block);
        let offset = caret_offset(&block).unwrap_or_else(|| utf16_len(&value));
        let offset = offset.min(utf16_len(&value));
        let (before, after) = split_utf16(&value, offset);

        if kind == "list" && before.trim().is_empty() && after.trim().is_empty() {
            let paragraph = convert_tag(&block, "p", "paragraph");
            let _ = paragraph.remove_attribute("data-checked");
            if let Some(check) = paragraph.query_selector(".md-check").ok().flatten() {
                let _ = paragraph.remove_child(&check);
            }
            Self::set_block_text(&paragraph, "");
            focus_block(&paragraph);
            set_caret(&paragraph, 0);
            self.sync_from_editor();
            return true;
        }

        let next_kind = if kind == "heading" {
            "paragraph"
        } else {
            kind.as_str()
        };
        let next_tag = if next_kind == "heading" {
            "h1"
        } else if next_kind == "list" {
            "div"
        } else {
            "p"
        };
        let next = new_block(&document(), next_tag, next_kind);
        for name in ["data-quote", "data-list", "data-indent", "data-checked"] {
            if let Some(value) = block.get_attribute(name) {
                // 任务列表续行与桌面一致：新项一律未勾选，不继承上一项的完成状态。
                let value = if name == "data-checked" {
                    "0".to_string()
                } else {
                    value
                };
                set_attr(&next, name, &value);
            }
        }
        if attr(&block, "data-block") == "list" && attr(&block, "data-list") == "ordered" {
            let number = attr(&block, "data-number").parse::<u64>().unwrap_or(1) + 1;
            set_attr(&next, "data-number", &number.to_string());
        }
        Self::set_block_text(&block, &before);
        Self::set_block_text(&next, &after);
        insert_after(&block, &next);
        if !attr(&next, "data-checked").is_empty() {
            Self::ensure_check_mark(&next);
        }
        focus_block(&next);
        set_caret(&next, 0);
        self.sync_from_editor();
        true
    }

    /// 在表格单元格间用 Tab / Shift+Tab 移动；不在表格内返回 false（交给缩进逻辑）。
    fn move_table_cell_focus(&mut self, backward: bool) -> bool {
        let Some(range) = dom::selected_range(&document()) else {
            return false;
        };
        let Some(ctx) = dom::table_cell_context(&range) else {
            return false;
        };
        let rows: Vec<Element> = dom::element_children(&ctx.body)
            .into_iter()
            .filter(|el| el.tag_name() == "TR")
            .collect();
        let mut cells: Vec<Element> = Vec::new();
        let mut current = 0usize;
        for (row_index, row) in rows.iter().enumerate() {
            let row_cells: Vec<Element> = dom::element_children(row)
                .into_iter()
                .filter(|el| matches!(el.tag_name().as_str(), "TD" | "TH"))
                .collect();
            if row_index == ctx.row_index {
                current = cells.len() + ctx.column.min(row_cells.len().saturating_sub(1));
            }
            cells.extend(row_cells);
        }
        if cells.is_empty() {
            return false;
        }
        let target = if backward {
            current.saturating_sub(1)
        } else {
            (current + 1).min(cells.len() - 1)
        };
        let cell = &cells[target];
        focus_block(cell);
        let len = cell
            .text_content()
            .unwrap_or_default()
            .encode_utf16()
            .count();
        set_caret(cell, len);
        true
    }

    fn indent_block(&mut self, outdent: bool) {
        let Some(block) = self.current_block() else {
            return;
        };
        if attr(&block, "data-block") != "list" {
            exec_command(&document(), "insertText", "  ");
            self.sync_from_editor();
            return;
        }
        let indent = attr(&block, "data-indent").parse::<usize>().unwrap_or(0);
        let next = if outdent {
            indent.saturating_sub(1)
        } else {
            indent + 1
        };
        set_attr(&block, "data-indent", &next.to_string());
        self.sync_from_editor();
    }

    /// 退格到块首时合并到上一块；返回 `true` 表示已处理。
    fn merge_with_previous(&mut self) -> bool {
        let Some(block) = self.current_block() else {
            return false;
        };
        let kind = attr(&block, "data-block");
        if matches!(kind.as_str(), "code" | "table" | "rule" | "front-matter") {
            return false;
        }
        if caret_offset(&block).unwrap_or(0) > 0 {
            return false;
        }
        let value = Self::editable_text(&block);
        if kind == "list" && value.trim().is_empty() {
            let paragraph = convert_tag(&block, "p", "paragraph");
            let _ = paragraph.remove_attribute("data-checked");
            Self::set_block_text(&paragraph, "");
            focus_block(&paragraph);
            set_caret(&paragraph, 0);
            self.sync_from_editor();
            return true;
        }

        let previous = previous_block(&self.editor, &block);
        let Some(previous) = previous else {
            return false;
        };
        let previous_kind = attr(&previous, "data-block");
        if previous_kind == "rule" {
            let _ = self.editor.remove_child(&previous);
            self.sync_from_editor();
            return true;
        }
        let previous_text = Self::editable_text(&previous);
        let join_at = utf16_len(&previous_text);
        Self::set_block_text(&previous, &format!("{previous_text}{value}"));
        let _ = self.editor.remove_child(&block);
        focus_block(&previous);
        set_caret(&previous, join_at);
        self.sync_from_editor();
        true
    }

    // ---------- 文件与本地存储 ----------

    fn open_file(&mut self) {
        #[cfg(target_family = "wasm")]
        {
            let app: Rc<RefCell<WebApp>> =
                APP.with(|cell| cell.borrow().as_ref().cloned().expect("应用实例应已初始化"));
            wasm_bindgen_futures::spawn_local(async move {
                if let Some((name, bytes)) = web_file_picker().await {
                    let mut app = app.borrow_mut();
                    if is_docx_file_name(&name) {
                        match crate::import::docx::docx_to_markdown(&bytes) {
                            Some(markdown) => {
                                app.load_document(&docx_document_name(&name), &markdown);
                                app.set_status("web_status_docx_imported");
                            }
                            None => app.set_status("web_status_import_failed"),
                        }
                        return;
                    }
                    let text = String::from_utf8_lossy(&bytes);
                    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
                    let html = is_html_file_name(&name);
                    let markdown = if html {
                        crate::import::html_to_markdown(&text)
                    } else {
                        text
                    };
                    let name = if html {
                        html_document_name(&name)
                    } else {
                        name
                    };
                    app.load_document(&name, &markdown);
                    if html {
                        app.set_status("web_status_html_imported");
                    }
                }
            });
        }
        #[cfg(not(target_family = "wasm"))]
        self.set_status("web_status_error");
    }

    fn download_file(&mut self) {
        self.commit_tab();
        // 下载即视为保存：清掉 tab 上相对本地文件的未保存标记。
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.mark_saved();
        }
        save_session(&self.tabs, self.active_tab);
        self.render_tabs();
        let name = self
            .tabs
            .get(self.active_tab)
            .map(|tab| tab.name.clone())
            .unwrap_or_else(|| "untitled.md".to_string());
        let markdown = self.current_markdown();
        #[cfg(target_family = "wasm")]
        {
            web_download(&name, &markdown, "text/markdown;charset=utf-8");
            self.set_status("web_status_saved");
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = markdown;
            self.set_status("web_status_error");
        }
    }

    // ---------- 自定义右键菜单 ----------

    /// 记住右键发生时的选区，避免点击菜单项后丢失格式作用范围。
    fn show_context_menu(&mut self, target: ContextTarget, mouse: &MouseEvent) {
        mouse.prevent_default();
        self.context_target = target;
        if target == ContextTarget::Live {
            self.saved_range = document()
                .default_view()
                .and_then(|view| view.get_selection().ok().flatten())
                .and_then(|selection| selection.get_range_at(0).ok())
                .map(|range| range.clone_range());
        } else {
            self.source_selection = Some((
                self.source.selection_start().ok().flatten().unwrap_or(0),
                self.source.selection_end().ok().flatten().unwrap_or(0),
            ));
        }
        let scope = match target {
            ContextTarget::Live => "live",
            ContextTarget::Source => "source",
        };
        // 光标位于表格单元格内时，额外显示表格增删行列的操作项。
        let in_table = self
            .saved_range
            .as_ref()
            .and_then(dom::table_cell_context)
            .is_some();
        if let Ok(nodes) = self.context_menu.query_selector_all("[data-scope]") {
            for index in 0..nodes.length() {
                let Some(node) = nodes.get(index) else {
                    continue;
                };
                if let Ok(el) = node.dyn_into::<HtmlElement>() {
                    let item_scope = attr(&el, "data-scope");
                    let table_visible = item_scope == "table" && in_table;
                    el.set_hidden(item_scope != "text" && item_scope != scope && !table_visible);
                }
            }
        }
        // 每次打开都先收起分组，保持菜单简短。
        if let Ok(nodes) = self.context_menu.query_selector_all(".menu-group-items") {
            for index in 0..nodes.length() {
                if let Some(node) = nodes.get(index)
                    && let Ok(el) = node.dyn_into::<HtmlElement>()
                {
                    el.set_hidden(true);
                }
            }
        }
        if let Ok(nodes) = self.context_menu.query_selector_all(".menu-group-toggle") {
            for index in 0..nodes.length() {
                if let Some(node) = nodes.get(index)
                    && let Ok(el) = node.dyn_into::<HtmlElement>()
                {
                    el.remove_attribute("data-expanded").ok();
                }
            }
        }
        self.context_menu.remove_attribute("hidden").ok();
        let width = self.context_menu.offset_width();
        let height = self.context_menu.offset_height();
        let viewport = web_sys::window();
        let max_x = viewport
            .as_ref()
            .and_then(|window| window.inner_width().ok())
            .and_then(|value| value.as_f64())
            .unwrap_or(1024.0) as i32
            - width
            - 4;
        let max_y = viewport
            .as_ref()
            .and_then(|window| window.inner_height().ok())
            .and_then(|value| value.as_f64())
            .unwrap_or(768.0) as i32
            - height
            - 4;
        let x = mouse.client_x().clamp(4, max_x.max(4));
        let y = mouse.client_y().clamp(4, max_y.max(4));
        self.context_menu
            .style()
            .set_property("left", &format!("{x}px"))
            .ok();
        self.context_menu
            .style()
            .set_property("top", &format!("{y}px"))
            .ok();
    }

    fn hide_context_menu(&self) {
        self.context_menu.set_attribute("hidden", "").ok();
    }

    /// Esc 时收起所有浮层，并撤销待处理的关闭请求。
    fn cancel_overlays(&mut self) {
        self.hide_context_menu();
        self.hide_draft_panel();
        self.hide_layout_menu();
        self.hide_export_menu();
        self.hide_more_menu();
        self.hide_print_dialog();
        if self.pending_close.take().is_some() {
            self.close_dialog.set_attribute("hidden", "").ok();
        }
        self.hide_table_dialog();
        self.hide_shortcut_help();
        self.hide_about_dialog();
        self.hide_find_bar();
    }

    fn run_context_action(&mut self, action: &str) {
        match action {
            "undo" | "redo" | "cut" | "copy" | "paste" | "select-all" => {
                if self.context_target == ContextTarget::Live {
                    self.restore_live_selection();
                    match action {
                        "select-all" => {
                            exec_command(&document(), "selectAll", "");
                        }
                        "paste" => self.paste_into_live(),
                        _ => {
                            exec_command(&document(), action, "");
                            self.sync_from_editor();
                        }
                    }
                } else {
                    self.run_source_text_action(action);
                }
            }
            "bold" | "italic" | "code" | "link" | "heading" | "quote" | "list" | "task"
            | "rule" | "table" => self.run_action(action),
            "row-above" | "row-below" | "col-left" | "col-right" | "row-delete" | "col-delete"
            | "table-delete" => self.edit_table(action),
            "insert-table" => self.request_table(ContextTarget::Source),
            _ => self.insert_source_snippet(action),
        }
    }

    fn restore_live_selection(&self) {
        self.editor.focus().ok();
        if let Some(range) = &self.saved_range
            && let Some(selection) = document()
                .default_view()
                .and_then(|view| view.get_selection().ok().flatten())
        {
            selection.remove_all_ranges().ok();
            selection.add_range(range).ok();
        }
    }

    fn source_range(&self) -> (u32, u32) {
        self.source_selection.unwrap_or_else(|| {
            (
                self.source.selection_start().ok().flatten().unwrap_or(0),
                self.source.selection_end().ok().flatten().unwrap_or(0),
            )
        })
    }

    fn run_source_text_action(&mut self, action: &str) {
        match action {
            "undo" | "redo" => {
                self.source.focus().ok();
                exec_command(&document(), action, "");
                self.on_source_input();
            }
            "copy" | "cut" => {
                let (start, end) = self.source_range();
                let value = self.source.value();
                let from = byte_offset(&value, start as usize);
                let to = byte_offset(&value, end as usize);
                let selected = value.get(from..to).unwrap_or("").to_string();
                clipboard_write(&selected);
                if action == "cut" {
                    self.replace_source_range(start, end, "");
                }
            }
            "paste" => self.paste_into_source(),
            "select-all" => {
                let length = utf16_len(&self.source.value()) as u32;
                self.source.set_selection_range(0, length).ok();
                self.source.focus().ok();
            }
            _ => {}
        }
    }

    fn replace_source_range(&mut self, start: u32, end: u32, insert: &str) {
        let value = self.source.value();
        let from = byte_offset(&value, start as usize);
        let to = byte_offset(&value, end as usize);
        let mut next = String::with_capacity(value.len() + insert.len());
        next.push_str(&value[..from]);
        next.push_str(insert);
        next.push_str(&value[to..]);
        self.source.set_value(&next);
        let caret = (start as usize + utf16_len(insert)) as u32;
        self.source.set_selection_range(caret, caret).ok();
        self.source.focus().ok();
        self.on_source_input();
    }

    fn paste_into_live(&self) {
        let app = APP.with(|cell| cell.borrow().as_ref().cloned().expect("应用实例应已初始化"));
        #[cfg(target_family = "wasm")]
        if let Some(promise) = clipboard_read() {
            wasm_bindgen_futures::spawn_local(async move {
                if let Ok(value) = wasm_bindgen_futures::JsFuture::from(promise).await
                    && let Some(text) = value.as_string()
                {
                    exec_command(&document(), "insertText", &text);
                    app.borrow_mut().sync_from_editor();
                }
            });
        }
        #[cfg(not(target_family = "wasm"))]
        let _ = app;
    }

    fn paste_into_source(&mut self) {
        let app = APP.with(|cell| cell.borrow().as_ref().cloned().expect("应用实例应已初始化"));
        #[cfg(target_family = "wasm")]
        if let Some(promise) = clipboard_read() {
            wasm_bindgen_futures::spawn_local(async move {
                if let Ok(value) = wasm_bindgen_futures::JsFuture::from(promise).await
                    && let Some(text) = value.as_string()
                {
                    let mut app = app.borrow_mut();
                    let (start, end) = app.source_range();
                    app.replace_source_range(start, end, &text);
                }
            });
        }
        #[cfg(not(target_family = "wasm"))]
        let _ = app;
    }

    fn insert_source_snippet(&mut self, action: &str) {
        let snippet = match action {
            "insert-heading" => "\n## 标题\n",
            "insert-list" => "\n- 列表项\n",
            "insert-task" => "\n- [ ] 任务项\n",
            "insert-quote" => "\n> 引用\n",
            "insert-code" => "\n```\n代码\n```\n",
            _ => return,
        };
        let (start, end) = self.source_range();
        self.replace_source_range(start, end, snippet);
    }

    /// 分屏模式下让预览跟随源码滚动，比例按各自可滚动高度换算。
    fn sync_split_scroll(&self) {
        if self.mode != ViewMode::Split {
            return;
        }
        let source_max = self
            .source
            .scroll_height()
            .saturating_sub(self.source.client_height());
        let ratio = if source_max > 0 {
            self.source.scroll_top() as f32 / source_max as f32
        } else {
            0.0
        };
        let preview_max = self
            .preview
            .scroll_height()
            .saturating_sub(self.preview.client_height());
        self.preview
            .set_scroll_top((ratio * preview_max as f32).round() as i32);
    }
}

// ---------- DOM 辅助 ----------

const SHELL: &str = r#"
<div class="shell">
  <header class="toolbar">
    <div class="brand">
      <svg class="brand-mark" viewBox="275 292 536 536" aria-hidden="true"><path fill="currentColor" d="M362 343H598C670 343 725 390 729 455 732 527 672 591 598 591H543L642 689C661 708 684 718 706 716 722 715 729 706 725 693 722 682 713 673 708 664 701 653 703 641 711 632 721 621 737 618 751 626 776 640 791 666 788 696 784 747 739 778 674 778 618 778 577 761 540 722L450 631C439 620 431 615 422 615L399 727C393 759 376 775 344 775H295L327 614C337 557 383 514 444 514H575C605 514 626 498 626 475C626 452 607 436 579 436H444C404 436 369 443 339 457L357 351C358 346 359 343 362 343Z"/></svg>
      <span data-i18n="web_brand"></span>
    </div>
    <div class="group">
      <button data-action="mode-live" data-i18n="web_mode_live"></button>
      <button data-action="mode-source" data-i18n="web_mode_source"></button>
      <button data-action="mode-preview" data-i18n="web_mode_preview"></button>
      <button data-action="mode-split" data-i18n="web_mode_split"></button>
    </div>
    <div class="group">
      <button data-action="undo" data-i18n-title="web_undo" title="Undo">↶</button>
      <button data-action="redo" data-i18n-title="web_redo" title="Redo">↷</button>
      <span class="group-sep" aria-hidden="true"></span>
      <button data-action="bold" class="format" title="Ctrl+B"><b>B</b></button>
      <button data-action="italic" class="format" title="Ctrl+I"><i>I</i></button>
      <button data-action="code" class="format" title="Code">&lt;/&gt;</button>
      <button data-action="link" class="format" title="Ctrl+K">Link</button>
      <button data-action="heading" class="format" title="Heading">H</button>
      <button data-action="quote" class="format" title="Quote">❝</button>
      <button data-action="list" class="format" title="List">•</button>
      <button data-action="task" class="format" title="Task">☑</button>
      <button data-action="rule" class="format" title="Rule">—</button>
      <button data-action="table" class="format" title="Table">▦</button>
      <button data-action="insert-image" class="format" data-i18n-title="web_insert_image" title="Image">▧</button>
    </div>
    <div class="group right">
      <button data-action="find" data-i18n-title="web_tip_find">⌕</button>
      <button data-action="outline" data-i18n="web_outline" data-i18n-title="web_tip_outline"></button>
      <button data-action="open" data-i18n="web_open" data-i18n-title="web_tip_open"></button>
      <span class="group-sep" aria-hidden="true"></span>
      <button id="export-toggle" data-i18n="web_export" data-i18n-title="web_tip_export" aria-haspopup="true">导出</button>
      <button id="copy-toggle" data-i18n="web_copy_rich" data-i18n-title="web_tip_copy_rich" aria-haspopup="true">复制</button>
      <span class="group-sep" aria-hidden="true"></span>
      <button id="theme-toggle" data-i18n="web_theme_title" data-i18n-title="web_tip_theme" aria-haspopup="true">主题</button>
      <button id="more-toggle" data-i18n-title="web_tip_more" aria-haspopup="true">⋯</button>
    </div>
  </header>
  <div id="export-popup" class="theme-popup" hidden>
    <button type="button" data-export="markdown" data-i18n="web_export_markdown">下载 Markdown</button>
    <button type="button" data-export="html" data-i18n="web_export_html">下载 HTML</button>
    <button type="button" data-export="epub" data-i18n="web_export_epub">下载 EPUB</button>
    <button type="button" data-export="pdf" data-i18n="web_export_pdf">打印 / 导出 PDF</button>
    <button type="button" data-export="page-setup" data-i18n="web_export_page_setup">页面设置…</button>
  </div>
  <div id="more-popup" class="theme-popup" hidden>
    <button type="button" data-action="focus" data-i18n="web_focus" data-i18n-title="web_tip_focus"></button>
    <button type="button" data-action="typewriter" data-i18n="web_typewriter" data-i18n-title="web_tip_typewriter"></button>
    <button type="button" data-action="quick-open" data-i18n="web_quick_open" data-i18n-title="web_tip_quick_open"></button>
    <button type="button" data-action="drafts" data-i18n="web_drafts" data-i18n-title="web_tip_drafts"></button>
    <button type="button" data-action="page-view" data-i18n="web_page_view" data-i18n-title="web_tip_page_view"></button>
    <button type="button" data-action="spellcheck" data-i18n="web_spellcheck" data-i18n-title="web_tip_spellcheck"></button>
    <button type="button" id="layout-toggle" data-i18n="web_layout_title" data-i18n-title="web_tip_layout" aria-haspopup="true">外观</button>
    <button type="button" data-action="shortcuts" data-i18n="web_shortcut_title" data-i18n-title="web_tip_shortcuts"></button>
    <button type="button" data-action="about" data-i18n="web_about" data-i18n-title="web_tip_about"></button>
  </div>
  <div id="copy-popup" class="theme-popup" hidden>
    <button type="button" data-copy-platform="generic" data-i18n="web_copy_rich_generic">通用（掘金 / CSDN）</button>
    <button type="button" data-copy-platform="wechat" data-i18n="web_copy_rich_wechat">微信公众号</button>
    <button type="button" data-copy-platform="zhihu" data-i18n="web_copy_rich_zhihu">知乎</button>
    <button type="button" data-copy-platform="toutiao" data-i18n="web_copy_rich_toutiao">今日头条</button>
  </div>
  <div id="theme-popup" class="theme-popup" hidden>
    <button type="button" data-theme-value="light" data-i18n="web_theme_light">浅色</button>
    <button type="button" data-theme-value="dark" data-i18n="web_theme_dark">深色</button>
    <button type="button" data-theme-value="sepia" data-i18n="web_theme_sepia">米黄</button>
    <button type="button" data-theme-value="nord" data-i18n="web_theme_nord">午夜蓝</button>
  </div>
  <div id="layout-popup" class="theme-popup layout-popup" hidden>
    <label class="layout-row">
      <span class="layout-row-head">
        <span data-i18n="web_layout_content_width"></span>
        <span id="layout-width-value">100%</span>
      </span>
      <input id="layout-width" type="range" min="60" max="140" step="5" value="100" />
    </label>
    <label class="layout-row">
      <span class="layout-row-head">
        <span data-i18n="web_layout_line_height"></span>
        <span id="layout-line-value">1.75</span>
      </span>
      <input id="layout-line" type="range" min="120" max="240" step="5" value="175" />
    </label>
    <label class="layout-row">
      <span class="layout-row-head">
        <span data-i18n="web_layout_font_size"></span>
        <span id="layout-font-value">14px</span>
      </span>
      <input id="layout-font" type="range" min="12" max="22" step="0.5" value="14" />
    </label>
    <button type="button" id="layout-reset" class="layout-reset" data-i18n="web_layout_reset"></button>
  </div>
  <div class="workspace">
    <aside class="outline-pane">
      <div class="outline-title" data-i18n="web_outline"></div>
      <div class="outline-list" id="outline"></div>
    </aside>
    <div class="doc-area">
      <nav class="tabs" id="tabs"></nav>
      <div class="find-bar" id="find-bar" hidden>
        <input id="find-input" type="text" />
        <span id="find-count" class="find-count"></span>
        <button data-find="prev" title="Shift+Enter">↑</button>
        <button data-find="next" title="Enter">↓</button>
        <label class="find-toggle"><input id="find-case" type="checkbox" data-i18n-title="web_find_case" /><span>Aa</span></label>
        <label class="find-toggle"><input id="find-word" type="checkbox" data-i18n-title="web_find_word" /><span>ab|</span></label>
        <input id="replace-input" type="text" />
        <button data-find="replace" data-i18n="web_find_replace"></button>
        <button data-find="replace-all" data-i18n="web_find_replace_all"></button>
        <button data-find="close" title="Esc">×</button>
      </div>
      <div class="panes">
        <section class="pane live-pane">
          <div class="doc" id="editor" contenteditable="true" spellcheck="false"></div>
        </section>
        <section class="pane source-pane">
          <textarea id="source" spellcheck="false" aria-label="Markdown"></textarea>
        </section>
        <section class="pane preview-pane">
          <div class="doc" id="preview"></div>
        </section>
      </div>
    </div>
  </div>
  <div class="draft-panel" id="draft-panel" hidden>
    <div class="draft-title" data-i18n="web_drafts"></div>
    <div class="draft-list" id="draft-list"></div>
  </div>
  <footer class="statusbar">
    <span id="status" data-i18n="web_status_ready"></span>
    <span id="lines"></span>
    <span id="chars"></span>
    <span id="words"></span>
    <span id="file-name"></span>
  </footer>
  <div class="context-menu" id="context-menu" hidden>
    <button data-context="undo" data-scope="text" data-i18n="web_ctx_undo"></button>
    <button data-context="redo" data-scope="text" data-i18n="web_ctx_redo"></button>
    <div class="menu-sep" data-scope="text"></div>
    <button data-context="cut" data-scope="text" data-i18n="web_ctx_cut"></button>
    <button data-context="copy" data-scope="text" data-i18n="web_ctx_copy"></button>
    <button data-context="paste" data-scope="text" data-i18n="web_ctx_paste"></button>
    <button data-context="select-all" data-scope="text" data-i18n="web_ctx_select_all"></button>
    <div class="menu-group">
    <button class="menu-group-toggle" data-scope="live" data-group="format" data-i18n="web_ctx_group_format"></button>
    <div class="menu-group-items" data-group="format" hidden>
      <button data-context="bold" data-scope="live" data-i18n="web_ctx_bold"></button>
      <button data-context="italic" data-scope="live" data-i18n="web_ctx_italic"></button>
      <button data-context="code" data-scope="live" data-i18n="web_ctx_code"></button>
      <button data-context="link" data-scope="live" data-i18n="web_ctx_link"></button>
      <button data-context="heading" data-scope="live" data-i18n="web_ctx_heading"></button>
      <button data-context="quote" data-scope="live" data-i18n="web_ctx_quote"></button>
      <button data-context="list" data-scope="live" data-i18n="web_ctx_list"></button>
      <button data-context="task" data-scope="live" data-i18n="web_ctx_task"></button>
      <button data-context="rule" data-scope="live" data-i18n="web_ctx_rule"></button>
      <button data-context="table" data-scope="live" data-i18n="web_ctx_table"></button>
    </div>
    </div>
    <div class="menu-group">
    <button class="menu-group-toggle" data-scope="table" data-group="table" data-i18n="web_ctx_group_table"></button>
    <div class="menu-group-items" data-group="table" hidden>
      <button data-context="row-above" data-scope="table" data-i18n="web_ctx_row_above"></button>
      <button data-context="row-below" data-scope="table" data-i18n="web_ctx_row_below"></button>
      <button data-context="col-left" data-scope="table" data-i18n="web_ctx_col_left"></button>
      <button data-context="col-right" data-scope="table" data-i18n="web_ctx_col_right"></button>
      <div class="menu-sep"></div>
      <button data-context="align-left" data-scope="table" data-i18n="web_ctx_align_left"></button>
      <button data-context="align-center" data-scope="table" data-i18n="web_ctx_align_center"></button>
      <button data-context="align-right" data-scope="table" data-i18n="web_ctx_align_right"></button>
      <div class="menu-sep"></div>
      <button data-context="row-delete" data-scope="table" data-i18n="web_ctx_row_delete"></button>
      <button data-context="col-delete" data-scope="table" data-i18n="web_ctx_col_delete"></button>
      <button data-context="table-delete" data-scope="table" data-i18n="web_ctx_table_delete"></button>
    </div>
    </div>
    <div class="menu-group">
    <button class="menu-group-toggle" data-scope="source" data-group="insert" data-i18n="web_ctx_group_insert"></button>
    <div class="menu-group-items" data-group="insert" hidden>
      <button data-context="insert-heading" data-scope="source" data-i18n="web_ctx_insert_heading"></button>
      <button data-context="insert-list" data-scope="source" data-i18n="web_ctx_insert_list"></button>
      <button data-context="insert-task" data-scope="source" data-i18n="web_ctx_insert_task"></button>
      <button data-context="insert-quote" data-scope="source" data-i18n="web_ctx_insert_quote"></button>
      <button data-context="insert-code" data-scope="source" data-i18n="web_ctx_insert_code"></button>
      <button data-context="insert-table" data-scope="source" data-i18n="web_ctx_insert_table"></button>
    </div>
    </div>
  </div>
  <div class="dialog-backdrop" id="close-dialog-backdrop" hidden>
    <div class="dialog">
      <div class="dialog-title" data-i18n="web_close_title"></div>
      <div class="dialog-body" data-i18n="web_close_body"></div>
      <div class="dialog-actions">
        <button data-close-action="draft" data-i18n="web_close_save_browser"></button>
        <button data-close-action="download" data-i18n="web_close_download"></button>
        <button data-close-action="discard" data-i18n="web_close_discard"></button>
        <button data-close-action="cancel" data-i18n="web_cancel"></button>
      </div>
    </div>
  </div>
  <div class="dialog-backdrop" id="table-dialog-backdrop" hidden>
    <div class="dialog">
      <div class="dialog-title" data-i18n="web_table_dialog_title"></div>
      <div class="table-fields">
        <label><span data-i18n="web_table_rows"></span><input id="table-rows" type="number" min="1" max="20" value="2" /></label>
        <label><span data-i18n="web_table_cols"></span><input id="table-cols" type="number" min="1" max="20" value="2" /></label>
      </div>
      <div class="dialog-actions">
        <button data-table-action="confirm" data-i18n="web_table_confirm"></button>
        <button data-table-action="cancel" data-i18n="web_cancel"></button>
      </div>
    </div>
  </div>
  <div class="dialog-backdrop" id="print-dialog-backdrop" hidden>
    <div class="dialog print-dialog">
      <div class="dialog-title" data-i18n="web_print_setup_title"></div>
      <div class="table-fields">
        <label><span data-i18n="web_print_paper"></span>
          <select id="print-paper">
            <option value="a4">A4</option>
            <option value="a5">A5</option>
            <option value="letter">Letter</option>
          </select>
        </label>
        <label><span data-i18n="web_print_orientation"></span>
          <select id="print-orientation">
            <option value="portrait" data-i18n="web_print_portrait"></option>
            <option value="landscape" data-i18n="web_print_landscape"></option>
          </select>
        </label>
        <label><span data-i18n="web_print_margin"></span>
          <input id="print-margin" type="range" min="0" max="30" step="1" value="0" />
          <span id="print-margin-value">0 mm</span>
        </label>
      </div>
      <div class="dialog-note" data-i18n="web_print_margin_hint"></div>
      <div class="dialog-actions">
        <button data-print-action="confirm" data-i18n="web_print_apply"></button>
        <button data-print-action="cancel" data-i18n="web_cancel"></button>
      </div>
    </div>
  </div>
  <div class="dialog-backdrop" id="quick-open-backdrop" hidden>
    <div class="dialog quick-open-dialog">
      <div class="dialog-title" data-i18n="web_quick_open_title"></div>
      <input id="quick-open-input" type="text" data-i18n-title="web_quick_open_hint" autocomplete="off" spellcheck="false" />
      <div class="quick-open-list" id="quick-open-list"></div>
      <div class="dialog-actions">
        <button data-quick-open="close" data-i18n="web_cancel"></button>
      </div>
    </div>
  </div>
  <div class="dialog-backdrop" id="shortcut-dialog-backdrop" hidden>
    <div class="dialog shortcut-dialog">
      <div class="dialog-title" data-i18n="web_shortcut_title"></div>
      <div class="shortcut-body">
        <h4 data-i18n="web_shortcut_group_features"></h4>
        <div data-i18n="web_shortcut_features" data-i18n-html></div>
        <h4 data-i18n="web_shortcut_group_format"></h4>
        <div data-i18n="web_shortcut_format" data-i18n-html></div>
        <h4 data-i18n="web_shortcut_group_block"></h4>
        <div data-i18n="web_shortcut_block" data-i18n-html></div>
        <h4 data-i18n="web_shortcut_group_edit"></h4>
        <div data-i18n="web_shortcut_edit" data-i18n-html></div>
        <h4 data-i18n="web_shortcut_group_global"></h4>
        <div data-i18n="web_shortcut_global" data-i18n-html></div>
      </div>
      <div class="dialog-actions">
        <button data-shortcut-action="close" data-i18n="web_cancel"></button>
      </div>
    </div>
  </div>
  <div class="dialog-backdrop" id="about-dialog-backdrop" hidden>
    <div class="dialog about-dialog">
      <div class="dialog-title" data-i18n="web_about_title"></div>
      <div class="dialog-body">
        <div data-i18n="web_about_desc"></div>
        <div class="about-links">
          <a class="about-link" href="https://github.com/launcher-rs/rumark" target="_blank" rel="noopener noreferrer" data-i18n="web_about_github"></a>
        </div>
      </div>
      <div class="dialog-actions">
        <button data-about-action="close" data-i18n="web_cancel"></button>
      </div>
    </div>
  </div>
</div>
"#;

/// 生成指定行列数的 Markdown 表格：第一行作表头，其余为空数据行。
fn table_markdown(rows: usize, cols: usize) -> String {
    let header = (1..=cols)
        .map(|index| format!("列 {index}"))
        .collect::<Vec<_>>()
        .join(" | ");
    // 统一左对齐，避免首列左对齐、其余右对齐造成内容贴边的割裂观感。
    let divider = (1..=cols).map(|_| ":---").collect::<Vec<_>>().join(" | ");
    let mut lines = vec![format!("\n| {header} |\n| {divider} |")];
    for _ in 1..rows {
        let cells = vec![""; cols].join(" | ");
        lines.push(format!("| {cells} |"));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn new_block(doc: &Document, tag: &str, kind: &str) -> HtmlElement {
    let block = element(doc, tag, "md-block");
    set_attr(&block, "data-block", kind);
    block.set_content_editable("true");
    block
}

fn convert_tag(block: &HtmlElement, tag: &str, kind: &str) -> HtmlElement {
    let doc = document();
    let next = element(&doc, tag, "md-block");
    for name in [
        "data-quote",
        "data-list",
        "data-indent",
        "data-number",
        "data-checked",
        "data-lang",
    ] {
        if let Some(value) = block.get_attribute(name) {
            set_attr(&next, name, &value);
        }
    }
    set_attr(&next, "data-block", kind);
    next.set_content_editable("true");
    while let Some(child) = block.first_child() {
        let _ = block.remove_child(&child);
        append(&next, &child);
    }
    // 勾选框属于块级装饰，转换后不能直接沿用；需要勾选框的任务项由调用方重新添加。
    let _ = next.remove_attribute("data-checked");
    if let Some(check) = next.query_selector(".md-check").ok().flatten() {
        let _ = next.remove_child(&check);
    }
    // 转成非列表块时清掉列表标记，否则标题/引用会错误显示列表圆点或序号。
    if kind != "list" {
        for name in ["data-list", "data-indent", "data-number"] {
            let _ = next.remove_attribute(name);
        }
    }
    replace_block(block, &next);
    next
}

fn replace_block(old: &Element, new: &Element) {
    if let Some(parent) = old.parent_node() {
        let _ = parent.insert_before(new, Some(old));
        let _ = parent.remove_child(old);
    }
}

fn insert_after(reference: &Element, new: &Element) {
    if let Some(parent) = reference.parent_node() {
        let _ = parent.insert_before(new, reference.next_sibling().as_ref());
    }
}

fn previous_block(root: &Element, block: &Element) -> Option<Element> {
    let mut current = root.first_element_child();
    let mut previous = None;
    while let Some(el) = current {
        if el.is_same_node(Some(block)) {
            return previous;
        }
        if el.get_attribute("data-block").is_some() {
            previous = Some(el.clone());
        }
        current = el.next_element_sibling();
    }
    None
}

fn focus_block(block: &Element) {
    if let Some(element) = block.dyn_ref::<HtmlElement>() {
        element.focus().ok();
    }
}

/// 统计 tbody 内的行数（只数 tr）。
fn count_rows(body: &Element) -> usize {
    dom::element_children(body)
        .iter()
        .filter(|el| el.tag_name() == "TR")
        .count()
}

/// 统计表格的列数（取表头行或第一行的单元格数）。
fn count_columns(body: &Element) -> usize {
    let first = dom::element_children(body)
        .into_iter()
        .find(|el| el.tag_name() == "TR");
    first
        .map(|row| {
            dom::element_children(&row)
                .iter()
                .filter(|el| matches!(el.tag_name().as_str(), "TD" | "TH"))
                .count()
        })
        .unwrap_or(0)
}

/// 取一行内第 index 个单元格（td 或 th）。
fn nth_cell(row: &Element, index: usize) -> Option<Element> {
    dom::element_children(row)
        .into_iter()
        .filter(|el| matches!(el.tag_name().as_str(), "TD" | "TH"))
        .nth(index)
}

/// 构造一行空数据行：列数与表头一致，单元格可编辑、带空文本节点供光标落脚。
fn make_table_row(doc: &Document, body: &Element, _column: usize) -> HtmlElement {
    let cols = count_columns(body);
    let row = dom::element(doc, "tr", "");
    for _ in 0..cols {
        let cell = dom::element(doc, "td", "");
        cell.set_content_editable("true");
        dom::append(&cell, &dom::text(doc, ""));
        dom::append(&row, &cell);
    }
    row
}

/// 聚焦单元格并把光标放到内容起点。
fn focus_cell(editor: &HtmlElement, cell: &Element) {
    editor.focus().ok();
    if let Some(he) = cell.dyn_ref::<HtmlElement>() {
        he.focus().ok();
    }
    dom::set_caret(cell, 0);
}

/// 聚焦一行的首个单元格。
fn focus_first_cell(editor: &HtmlElement, row: &Element) {
    if let Some(cell) = nth_cell(row, 0) {
        focus_cell(editor, &cell);
    }
}

/// 删除后把光标放到附近仍存在的单元格，避免焦点丢失。
fn keep_focus_near(editor: &HtmlElement, body: &Element, row_index: usize, column: usize) {
    let rows: Vec<Element> = dom::element_children(body)
        .into_iter()
        .filter(|el| el.tag_name() == "TR")
        .collect();
    let row = rows
        .get(row_index)
        .cloned()
        .or_else(|| rows.last().cloned());
    if let Some(row) = row {
        let cell = nth_cell(&row, column)
            .or_else(|| nth_cell(&row, 0))
            .or_else(|| {
                dom::element_children(&row)
                    .into_iter()
                    .find(|el| matches!(el.tag_name().as_str(), "TD" | "TH"))
            });
        if let Some(cell) = cell {
            focus_cell(editor, &cell);
        }
    }
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// 单个文本节点的文本，供查找拼接使用。
/// 必须与 `dom::range_for` 使用同一口径（原始 textContent，含零宽占位符），
/// 否则命中偏移会与 DOM Range 错位。
fn text_of_node(node: &web_sys::Node) -> String {
    node.text_content().unwrap_or_default()
}

fn split_utf16(value: &str, units: usize) -> (String, String) {
    let mut before = String::new();
    let mut used = 0;
    for ch in value.chars() {
        let mut buffer = [0u16; 2];
        let len = ch.encode_utf16(&mut buffer).len();
        if used + len > units {
            break;
        }
        before.push(ch);
        used += len;
    }
    let after = value[before.len()..].to_string();
    (before, after)
}

fn exec_command(doc: &Document, command: &str, value: &str) -> bool {
    let Ok(exec) = js_sys::Reflect::get(doc.as_ref(), &JsValue::from_str("execCommand")) else {
        return false;
    };
    let Some(function) = exec.dyn_ref::<js_sys::Function>() else {
        return false;
    };
    function
        .call2(doc, &JsValue::from_str(command), &JsValue::from_str(value))
        .ok()
        .and_then(|result| result.as_bool())
        .unwrap_or(false)
}

/// 把 UTF-16 偏移换算成字符串字节偏移。
fn byte_offset(value: &str, units: usize) -> usize {
    let mut used = 0;
    for (index, ch) in value.char_indices() {
        if used == units {
            return index;
        }
        let mut buffer = [0u16; 2];
        used += ch.encode_utf16(&mut buffer).len();
    }
    value.len()
}

#[cfg(target_family = "wasm")]
fn clipboard_read() -> Option<js_sys::Promise> {
    let window = web_sys::window()?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator")).ok()?;
    let clipboard = js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard")).ok()?;
    let read = js_sys::Reflect::get(&clipboard, &JsValue::from_str("readText")).ok()?;
    let function = read.dyn_ref::<js_sys::Function>()?;
    function
        .call0(&clipboard)
        .ok()?
        .dyn_into::<js_sys::Promise>()
        .ok()
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen(module = "/clipboard-helper.js")]
extern "C" {
    #[wasm_bindgen(catch, js_name = "writeRichClipboard")]
    async fn write_rich_clipboard_js(html: &str, plain_text: &str) -> Result<(), JsValue>;
}

/// 写富文本剪贴板：同时提供 text/html 与 text/plain 两个分支。
#[cfg(target_family = "wasm")]
fn clipboard_write_rich(html: &str, plain_text: &str) {
    let html = html.to_string();
    let plain_text = plain_text.to_string();
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(err) = write_rich_clipboard_js(&html, &plain_text).await {
            web_sys::console::error_1(&format!("复制富文本失败: {err:?}").into());
        }
    });
}

#[cfg(not(target_family = "wasm"))]
fn clipboard_write_rich(_html: &str, _plain_text: &str) {}

#[cfg(target_family = "wasm")]
fn clipboard_write(text: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(navigator) = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
    else {
        return;
    };
    let Ok(clipboard) = js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard")) else {
        return;
    };
    let Ok(write) = js_sys::Reflect::get(&clipboard, &JsValue::from_str("writeText")) else {
        return;
    };
    let Some(function) = write.dyn_ref::<js_sys::Function>() else {
        return;
    };
    let _ = function.call1(&clipboard, &JsValue::from_str(text));
}

#[cfg(not(target_family = "wasm"))]
fn clipboard_write(_text: &str) {}

/// 取容器内第 `index` 个标题块。
fn nth_heading(root: &Element, index: usize) -> Option<HtmlElement> {
    let nodes = root.query_selector_all("[data-block='heading']").ok()?;
    nodes.get(index as u32)?.dyn_into::<HtmlElement>().ok()
}

/// 找到第 `index` 个 Markdown 标题所在行，供源码模式定位。
fn heading_line(markdown: &str, index: usize) -> Option<usize> {
    let target = markdown::headings(markdown).get(index)?.text.clone();
    let lines: Vec<&str> = markdown.lines().collect();
    for (line, value) in lines.iter().enumerate() {
        let trimmed = value.trim_start();
        let level = trimmed.bytes().take_while(|byte| *byte == b'#').count();
        if (1..=6).contains(&level)
            && trimmed.as_bytes().get(level) == Some(&b' ')
            && trimmed[level..].trim() == target
        {
            return Some(line);
        }
        if value.trim() == target
            && lines.get(line + 1).is_some_and(|next| {
                !next.is_empty() && next.chars().all(|ch| ch == '=' || ch == '-')
            })
        {
            return Some(line);
        }
    }
    None
}

fn unique_untitled(tabs: &[DocumentTab]) -> String {
    let base = "untitled.md";
    if !tabs.iter().any(|tab| tab.name == base) {
        return base.to_string();
    }
    let mut number = 2;
    loop {
        let name = format!("untitled-{number}.md");
        if !tabs.iter().any(|tab| tab.name == name) {
            return name;
        }
        number += 1;
    }
}

// ---------- 浏览器存储与文件 ----------

fn load_session() -> SessionState {
    let Some(Some(storage)) = web_sys::window().and_then(|window| window.local_storage().ok())
    else {
        return default_session();
    };
    if let Ok(Some(raw)) = storage.get_item(SESSION_KEY)
        && let Ok(mut state) = serde_json::from_str::<SessionState>(&raw)
        && !state.tabs.is_empty()
    {
        state.active = state.active.min(state.tabs.len() - 1);
        // 旧会话没有 baseline：把当前内容视为已保存，避免误报未保存更改。
        for tab in &mut state.tabs {
            if tab.baseline.is_none() {
                tab.baseline = Some(tab.markdown.clone());
            }
        }
        return state;
    }
    if let Ok(Some(text)) = storage.get_item(LEGACY_DRAFT_KEY) {
        return SessionState {
            tabs: vec![DocumentTab::new("untitled.md".to_string(), text, false)],
            active: 0,
        };
    }
    default_session()
}

fn default_session() -> SessionState {
    SessionState {
        tabs: vec![DocumentTab::new(
            "untitled.md".to_string(),
            SAMPLE_MD.to_string(),
            false,
        )],
        active: 0,
    }
}

fn save_session(tabs: &[DocumentTab], active: usize) {
    let Some(Some(storage)) = web_sys::window().and_then(|window| window.local_storage().ok())
    else {
        return;
    };
    let state = SessionState {
        tabs: tabs.to_vec(),
        active,
    };
    if let Ok(raw) = serde_json::to_string(&state) {
        let _ = storage.set_item(SESSION_KEY, &raw);
    }
}

fn load_drafts() -> Vec<BrowserDraft> {
    let Some(Some(storage)) = web_sys::window().and_then(|window| window.local_storage().ok())
    else {
        return Vec::new();
    };
    storage
        .get_item(DRAFTS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<BrowserDraft>>(&raw).ok())
        .unwrap_or_default()
}

fn save_drafts(drafts: &[BrowserDraft]) {
    let Some(Some(storage)) = web_sys::window().and_then(|window| window.local_storage().ok())
    else {
        return;
    };
    if let Ok(raw) = serde_json::to_string(drafts) {
        let _ = storage.set_item(DRAFTS_KEY, &raw);
    }
}

/// 把一份文档存进浏览器草稿库；同名草稿直接覆盖。
fn save_draft(name: &str, markdown: &str) {
    let mut drafts = load_drafts();
    if let Some(draft) = drafts.iter_mut().find(|draft| draft.name == name) {
        draft.markdown = markdown.to_string();
    } else {
        drafts.push(BrowserDraft {
            name: name.to_string(),
            markdown: markdown.to_string(),
        });
    }
    save_drafts(&drafts);
}

/// Web 端默认排版偏好：行距沿用原样式 1.75，正文字号沿用 14px。
fn web_default_layout() -> EditorLayoutPreferences {
    EditorLayoutPreferences {
        line_height: 1.75,
        font_size: 14.0,
        ..EditorLayoutPreferences::DEFAULT
    }
}

/// 读取浏览器本地保存的排版偏好，非法值回退到 Web 默认值。
fn load_layout_preferences() -> EditorLayoutPreferences {
    let storage = web_sys::window()
        .and_then(|window| window.local_storage().ok())
        .flatten();
    let read = |key: &str| -> Option<f32> {
        storage
            .as_ref()?
            .get_item(key)
            .ok()
            .flatten()
            .and_then(|value| value.parse::<f32>().ok())
    };
    let defaults = web_default_layout();
    EditorLayoutPreferences {
        content_width_scale: read(CONTENT_WIDTH_SCALE_KEY).unwrap_or(defaults.content_width_scale),
        line_height: read(LINE_HEIGHT_KEY).unwrap_or(defaults.line_height),
        font_size: read(FONT_SIZE_KEY).unwrap_or(defaults.font_size),
    }
    .sanitized_or(defaults)
}

/// 保存排版偏好到浏览器本地。
fn save_layout_preferences(layout: EditorLayoutPreferences) {
    if let Some(Some(storage)) = web_sys::window().and_then(|window| window.local_storage().ok()) {
        let _ = storage.set_item(
            CONTENT_WIDTH_SCALE_KEY,
            &layout.content_width_scale.to_string(),
        );
        let _ = storage.set_item(LINE_HEIGHT_KEY, &layout.line_height.to_string());
        let _ = storage.set_item(FONT_SIZE_KEY, &layout.font_size.to_string());
    }
}

/// 读取拼写检查开关（默认关闭）。
fn load_spellcheck() -> bool {
    web_sys::window()
        .and_then(|window| window.local_storage().ok())
        .flatten()
        .and_then(|storage| storage.get_item(SPELLCHECK_KEY).ok().flatten())
        .as_deref()
        == Some("1")
}

fn save_spellcheck(enabled: bool) {
    if let Some(Some(storage)) = web_sys::window().and_then(|window| window.local_storage().ok()) {
        let _ = storage.set_item(SPELLCHECK_KEY, if enabled { "1" } else { "0" });
    }
}

/// 读取纸张视图开关（默认关闭）。
fn load_page_view() -> bool {
    web_sys::window()
        .and_then(|window| window.local_storage().ok())
        .flatten()
        .and_then(|storage| storage.get_item(PAGE_VIEW_KEY).ok().flatten())
        .as_deref()
        == Some("1")
}

fn save_page_view(enabled: bool) {
    if let Some(Some(storage)) = web_sys::window().and_then(|window| window.local_storage().ok()) {
        let _ = storage.set_item(PAGE_VIEW_KEY, if enabled { "1" } else { "0" });
    }
}

fn load_theme() -> Option<String> {
    web_sys::window()?
        .local_storage()
        .ok()??
        .get_item(THEME_KEY)
        .ok()
        .flatten()
}

fn save_theme(theme: &str) {
    if let Some(Some(storage)) = web_sys::window().and_then(|w| w.local_storage().ok()) {
        let _ = storage.set_item(THEME_KEY, theme);
    }
}

/// 读取专注模式偏好（默认关闭）。
fn load_focus_mode() -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok())
        .flatten()
        .and_then(|storage| storage.get_item(FOCUS_KEY).ok().flatten())
        .as_deref()
        == Some("1")
}

fn save_focus_mode(enabled: bool) {
    if let Some(Some(storage)) = web_sys::window().and_then(|w| w.local_storage().ok()) {
        let _ = storage.set_item(FOCUS_KEY, if enabled { "1" } else { "0" });
    }
}

/// 读取打字机模式偏好（默认关闭）。
fn load_typewriter_mode() -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok())
        .flatten()
        .and_then(|storage| storage.get_item(TYPEWRITER_KEY).ok().flatten())
        .as_deref()
        == Some("1")
}

fn save_typewriter_mode(enabled: bool) {
    if let Some(Some(storage)) = web_sys::window().and_then(|w| w.local_storage().ok()) {
        let _ = storage.set_item(TYPEWRITER_KEY, if enabled { "1" } else { "0" });
    }
}

/// 判断拖入的文件是否是可当作 Markdown 打开的文件（含可导入转换的 HTML / Word）。
fn is_markdown_file(file: &web_sys::File) -> bool {
    let name = file.name().to_lowercase();
    if [
        ".md",
        ".markdown",
        ".mdown",
        ".mkd",
        ".txt",
        ".html",
        ".htm",
        ".docx",
    ]
    .iter()
    .any(|extension| name.ends_with(extension))
    {
        return true;
    }
    matches!(
        file.type_().as_str(),
        "text/markdown"
            | "text/plain"
            | "text/html"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    )
}

/// 判断文件名是否为 HTML（用于打开 / 拖入时自动转成 Markdown）。
fn is_html_file_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".html") || lower.ends_with(".htm")
}

/// 判断文件名是否为 Word 文档（`.docx`）。
fn is_docx_file_name(name: &str) -> bool {
    name.to_lowercase().ends_with(".docx")
}

/// 取 UTF-16 偏移处之后的第一个字符（光标右侧字符）。
fn next_utf16_char(text: &str, offset: usize) -> Option<char> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if offset >= units.len() {
        return None;
    }
    String::from_utf16_lossy(&units[offset..]).chars().next()
}

/// 以当前光标为基准移动 / 扩展选区（UTF-16 偏移，负数向前）。
fn set_web_caret_relative(anchor_delta: i64, head_delta: i64) {
    let doc = document();
    let Some(selection) = doc
        .default_view()
        .and_then(|view| view.get_selection().ok().flatten())
    else {
        return;
    };
    if selection.range_count() == 0 {
        return;
    }
    let Ok(range) = selection.get_range_at(0) else {
        return;
    };
    let (Ok(container), Ok(offset)) = (range.start_container(), range.start_offset()) else {
        return;
    };
    let clamp = |delta: i64| (i64::from(offset) + delta).max(0) as u32;
    let _ = range.set_start(&container, clamp(anchor_delta));
    let _ = range.set_end(&container, clamp(head_delta));
    let _ = selection.remove_all_ranges();
    let _ = selection.add_range(&range);
}

/// 把 HTML / Word 文件名改成对应的 Markdown 文件名，避免 tab 上仍显示原扩展名。
fn html_document_name(name: &str) -> String {
    replace_document_extension(name, &[".html", ".htm"])
}

fn docx_document_name(name: &str) -> String {
    replace_document_extension(name, &[".docx"])
}

fn replace_document_extension(name: &str, suffixes: &[&str]) -> String {
    let lower = name.to_lowercase();
    for suffix in suffixes {
        if lower.ends_with(suffix) && name.len() >= suffix.len() {
            return format!("{}.md", &name[..name.len() - suffix.len()]);
        }
    }
    format!("{name}.md")
}

async fn read_file_text(file: &web_sys::File) -> Option<String> {
    use futures::channel::oneshot;

    let reader = web_sys::FileReader::new().ok()?;
    let (sender, receiver) = oneshot::channel::<String>();
    let on_load = Closure::once_into_js({
        let reader = reader.clone();
        move || {
            if let Ok(result) = reader.result()
                && let Some(text) = result.as_string()
            {
                let _ = sender.send(text);
            }
        }
    });
    reader.set_onload(Some(on_load.as_ref().unchecked_ref()));
    reader.read_as_text(file).ok()?;
    receiver.await.ok()
}

/// 把本地文件读成字节数组，供 DOCX（ZIP）导入解析使用。
async fn read_file_bytes(file: &web_sys::File) -> Option<Vec<u8>> {
    use futures::channel::oneshot;

    let reader = web_sys::FileReader::new().ok()?;
    let (sender, receiver) = oneshot::channel::<Vec<u8>>();
    let on_load = Closure::once_into_js({
        let reader = reader.clone();
        move || {
            if let Ok(result) = reader.result()
                && let Some(buffer) = result.dyn_ref::<js_sys::ArrayBuffer>()
            {
                let _ = sender.send(js_sys::Uint8Array::new(buffer).to_vec());
            }
        }
    });
    reader.set_onload(Some(on_load.as_ref().unchecked_ref()));
    reader.read_as_array_buffer(file).ok()?;
    receiver.await.ok()
}

/// 判断拖入的文件是否为可内嵌的图片。
fn is_image_file(file: &web_sys::File) -> bool {
    let name = file.name().to_lowercase();
    if [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".svg", ".avif",
    ]
    .iter()
    .any(|extension| name.ends_with(extension))
    {
        return true;
    }
    file.type_().to_lowercase().starts_with("image/")
}

/// 把图片文件读成 `data:<mime>;base64,...`，供 Markdown 内嵌，绕开浏览器无法读本地路径的限制。
async fn read_file_data_url(file: &web_sys::File) -> Option<String> {
    use futures::channel::oneshot;

    let reader = web_sys::FileReader::new().ok()?;
    let (sender, receiver) = oneshot::channel::<String>();
    let on_load = Closure::once_into_js({
        let reader = reader.clone();
        move || {
            if let Ok(result) = reader.result()
                && let Some(url) = result.as_string()
            {
                let _ = sender.send(url);
            }
        }
    });
    reader.set_onload(Some(on_load.as_ref().unchecked_ref()));
    reader.read_as_data_url(file).ok()?;
    receiver.await.ok()
}

/// 弹出系统文件选择器挑选一张或多张图片，读成 `(文件名, data URI)` 列表。
#[cfg(target_family = "wasm")]
async fn web_image_picker() -> Vec<(String, String)> {
    use web_sys::HtmlInputElement;

    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return Vec::new();
    };
    let Ok(input) = document.create_element("input") else {
        return Vec::new();
    };
    let Ok(input) = input.dyn_into::<HtmlInputElement>() else {
        return Vec::new();
    };
    input.set_type("file");
    input.set_multiple(true);
    input.set_accept("image/*");
    input.style().set_property("display", "none").ok();
    let Some(body) = document.body() else {
        return Vec::new();
    };
    if body.append_child(&input).is_err() {
        return Vec::new();
    }

    let (sender, receiver) = futures::channel::oneshot::channel::<Vec<web_sys::File>>();
    let on_change = Closure::once_into_js({
        let input = input.clone();
        move || {
            let files: Vec<web_sys::File> = input
                .files()
                .map(|list| {
                    (0..list.length())
                        .filter_map(|index| list.get(index))
                        .collect()
                })
                .unwrap_or_default();
            let _ = sender.send(files);
        }
    });
    input.set_onchange(Some(on_change.as_ref().unchecked_ref()));
    input.click();
    let files = receiver.await.unwrap_or_default();
    input.remove();

    let mut result = Vec::new();
    for file in files {
        if let Some(url) = read_file_data_url(&file).await {
            result.push((file.name(), url));
        }
    }
    result
}

#[cfg(not(target_family = "wasm"))]
async fn web_image_picker() -> Vec<(String, String)> {
    Vec::new()
}

#[cfg(target_family = "wasm")]
async fn web_file_picker() -> Option<(String, Vec<u8>)> {
    use web_sys::HtmlInputElement;

    let document = document();
    let input: HtmlInputElement = document.create_element("input").ok()?.dyn_into().ok()?;
    input.set_type("file");
    input.set_accept(".md,.markdown,.txt,.html,.htm,.docx,text/markdown,text/plain,text/html,application/vnd.openxmlformats-officedocument.wordprocessingml.document");
    input.style().set_property("display", "none").ok()?;
    document.body()?.append_child(&input).ok()?;

    let (sender, receiver) = futures::channel::oneshot::channel::<web_sys::File>();
    let on_change = Closure::once_into_js({
        let input = input.clone();
        move || {
            if let Some(file) = input.files().and_then(|files| files.get(0)) {
                let _ = sender.send(file);
            }
        }
    });
    input.set_onchange(Some(on_change.as_ref().unchecked_ref()));
    input.click();
    let file = receiver.await.ok()?;
    input.remove();
    let name = file.name();
    let bytes = if is_docx_file_name(&name) {
        read_file_bytes(&file).await?
    } else {
        read_file_text(&file).await?.into_bytes()
    };
    Some((name, bytes))
}

#[cfg(not(target_family = "wasm"))]
async fn web_file_picker() -> Option<(String, Vec<u8>)> {
    None
}

#[cfg(target_family = "wasm")]
fn web_download(name: &str, text: &str, mime: &str) {
    use web_sys::{Blob, BlobPropertyBag, Url};

    let parts = js_sys::Array::new();
    parts.push(&JsValue::from_str(text));
    let bag = BlobPropertyBag::new();
    bag.set_type(mime);
    if let Ok(blob) = Blob::new_with_str_sequence_and_options(&parts, &bag)
        && let Ok(url) = Url::create_object_url_with_blob(&blob)
    {
        if let Some(document) = web_sys::window().and_then(|w| w.document())
            && let Ok(a) = document.create_element("a")
        {
            a.set_attribute("href", &url).ok();
            a.set_attribute("download", name).ok();
            if let Ok(node) = a.dyn_into::<HtmlElement>() {
                node.click();
            }
        }
        let _ = Url::revoke_object_url(&url);
    }
}

#[cfg(not(target_family = "wasm"))]
fn web_download(_name: &str, _text: &str, _mime: &str) {}

/// 下载二进制内容（EPUB 等）：Blob 由字节序列构造。
#[cfg(all(target_family = "wasm", feature = "export-epub"))]
fn web_download_bytes(name: &str, bytes: &[u8], mime: &str) {
    use web_sys::{Blob, BlobPropertyBag, Url};

    let array = js_sys::Uint8Array::from(bytes);
    let buffer = array.buffer();
    let parts = js_sys::Array::new();
    parts.push(&buffer);
    let bag = BlobPropertyBag::new();
    bag.set_type(mime);
    if let Ok(blob) = Blob::new_with_buffer_source_sequence_and_options(&parts, &bag)
        && let Ok(url) = Url::create_object_url_with_blob(&blob)
    {
        if let Some(document) = web_sys::window().and_then(|w| w.document())
            && let Ok(a) = document.create_element("a")
        {
            a.set_attribute("href", &url).ok();
            a.set_attribute("download", name).ok();
            if let Ok(node) = a.dyn_into::<HtmlElement>() {
                node.click();
            }
        }
        let _ = Url::revoke_object_url(&url);
    }
}

#[cfg(all(not(target_family = "wasm"), feature = "export-epub"))]
fn web_download_bytes(_name: &str, _bytes: &[u8], _mime: &str) {}

/// 从预览 DOM 收集已渲染的 Mermaid SVG（源码去首尾空白 → SVG 文本）。
#[cfg(feature = "export-epub")]
fn collect_preview_mermaid_svgs(preview: &HtmlElement) -> HashMap<String, String> {
    let mut svgs = HashMap::new();
    let Ok(blocks) = preview.query_selector_all(".md-mermaid-block") else {
        return svgs;
    };
    for index in 0..blocks.length() {
        let Some(block) = blocks
            .get(index)
            .and_then(|node| node.dyn_into::<Element>().ok())
        else {
            continue;
        };
        let source = block
            .query_selector(".md-mermaid-source")
            .ok()
            .flatten()
            .and_then(|code| code.text_content())
            .unwrap_or_default();
        let key = source.trim().to_string();
        if key.is_empty() {
            continue;
        }
        if let Some(svg) = block
            .query_selector(".md-mermaid-preview svg")
            .ok()
            .flatten()
            .map(|svg| svg.outer_html())
        {
            svgs.insert(key, svg);
        }
    }
    svgs
}

/// 把预览里的 Mermaid SVG 规整为按容器宽度缩放（打印 / 导出前调用）。
///
/// Mermaid 输出常带固定 `width` 属性与内联样式，仅靠 CSS `max-width` 在打印时仍可能被裁切；
/// 直接写死 `width:100%;height:auto` 由 viewBox 等比缩放最稳。
fn normalize_preview_svgs(preview: &HtmlElement) {
    let Ok(list) = preview.query_selector_all(".md-mermaid-preview svg") else {
        return;
    };
    for index in 0..list.length() {
        let Some(node) = list.get(index) else {
            continue;
        };
        let Some(svg) = node.dyn_ref::<Element>() else {
            continue;
        };
        let _ = svg.set_attribute("width", "100%");
        let _ = svg.set_attribute("preserveAspectRatio", "xMidYMid meet");
        let _ = svg.set_attribute(
            "style",
            "display:block;width:100%;height:auto;max-width:100%;",
        );
    }
}

/// 导出 HTML 前清理预览副本：去掉 Front Matter 与 Mermaid 源码折叠块，只留正文，
/// 并把手动分页标记转成分页元素。
fn clean_preview_html(preview: &HtmlElement) -> String {
    let fallback = || preview.inner_html();
    let Ok(node) = preview.clone_node_with_deep(true) else {
        return fallback();
    };
    let Ok(clone) = node.dyn_into::<HtmlElement>() else {
        return fallback();
    };
    // `[page-break]` / `\newpage` 段落 → 分页元素（HTML 导出与打印共用）。
    if let Ok(list) = clone.query_selector_all("[data-block='paragraph']") {
        for index in (0..list.length()).rev() {
            let Some(element) = list
                .get(index)
                .and_then(|node| node.dyn_into::<Element>().ok())
            else {
                continue;
            };
            if !crate::page_break::is_page_break_marker(&element.text_content().unwrap_or_default())
            {
                continue;
            }
            let marker = dom::element(&document(), "div", "print-page-break");
            if let Some(parent) = element.parent_node() {
                let _ = parent.insert_before(&marker, Some(&element));
            }
            element.remove();
        }
    }
    for selector in ["[data-block='front-matter']", ".md-mermaid-source-wrap"] {
        let Ok(list) = clone.query_selector_all(selector) else {
            continue;
        };
        for index in (0..list.length()).rev() {
            if let Some(element) = list
                .get(index)
                .and_then(|node| node.dyn_into::<Element>().ok())
            {
                element.remove();
            }
        }
    }
    clone.inner_html()
}

/// 等待预览里的 Mermaid 异步渲染结束（最多 `timeout_ms` 毫秒）后执行导出 / 打印。
///
/// 渲染是 `spawn_local` 发起的异步任务：同步读取 DOM 只会拿到「正在渲染」占位符。
fn spawn_after_mermaid_settles(root: HtmlElement, timeout_ms: i32, task: impl FnOnce() + 'static) {
    wasm_bindgen_futures::spawn_local(async move {
        let mut waited = 0;
        while waited < timeout_ms && has_pending_mermaid(&root) {
            sleep_ms(100).await;
            waited += 100;
        }
        task();
    });
}

/// 预览里是否还有处于加载状态的 Mermaid 图。
fn has_pending_mermaid(root: &HtmlElement) -> bool {
    root.query_selector_all("[data-mermaid-state='loading']")
        .map(|list| list.length() > 0)
        .unwrap_or(false)
}

/// 用 `setTimeout` 实现的异步等待（不引入额外的定时器依赖）。
async fn sleep_ms(milliseconds: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        if let Some(window) = web_sys::window() {
            let _ = window
                .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, milliseconds);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}
