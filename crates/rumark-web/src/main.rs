//! 拾墨 Web：基于 rgpui wasm 的 Markdown 编辑器。
//!
//! Web 平台下 `run_embedded` 会立即返回，因此必须用线程局部变量保活
//! `ApplicationHandle`，否则事件闭包会被回收并触发 wasm-bindgen panic。

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use rgpui::*;
use rgpui::{
    AnyElement, AnyWindowHandle, App, AppContext, AsyncApp, ButtonVariants, Context,
    input_ui::{InputEvent, InputState, TextArea},
};
use rumark_core::i18n::I18nManager;
use std::cell::RefCell;

// Ctrl+S 下载动作。
actions!(rumark_web, [SaveDocument]);

#[cfg(target_family = "wasm")]
thread_local! {
    /// Web 平台 run_embedded 返回后立即返回，句柄必须保活，否则事件闭包会被回收。
    static APPLICATION: RefCell<Option<rgpui::ApplicationHandle>> = const { RefCell::new(None) };
}

const SAMPLE_MD: &str = r#"# 拾墨 Web

这是一个运行在浏览器里的 **Markdown 编辑器**（基于 `rgpui` wasm）。

## 已接通

- workspace 多 crate：`rumark` / `rumark-core` / `rumark-web`
- 共享 crate `rumark-core`（i18n / 文本偏移 / 应用标识）
- 实时预览、模式切换、本地打开/下载、状态栏

## 下一步

1. 把编辑器核心下沉到 `rumark-core`
2. 抽象桌面能力（存储 / 网络 / 对话框）
3. 接入真实块编辑器 UI（所见即所得）

> 提示：在源码区任意修改，预览会立即更新。

`cargo build --target wasm32-unknown-unknown`
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Split,
    Source,
    Preview,
}

fn main() {
    #[cfg(target_family = "wasm")]
    rgpui_platform::web_init();

    // 开启 DOM 层：让预览等静态文本成为真实 DOM 文本，可被浏览器原生选中/复制。
    #[cfg(target_family = "wasm")]
    rgpui::set_dom_layer_enabled(true);

    let app = {
        #[cfg(target_family = "wasm")]
        {
            rgpui_platform::single_threaded_web()
        }
        #[cfg(not(target_family = "wasm"))]
        {
            rgpui_platform::application()
        }
    };

    let launch = move |cx: &mut App| {
        rgpui::theme::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        rgpui::input_ui::init(cx);
        I18nManager::init_with_language_id(cx, "zh-CN");

        // Ctrl+S：下载当前文档
        cx.on_global_action(SaveDocument, Some("ctrl-s"), |window, cx| {
            if let Some(Some(root)) = window.root::<RumarkWebApp>() {
                root.update(cx, |this, cx| this.download_file(cx));
            }
        });

        let options = WindowOptions {
            window_bounds: None,
            ..Default::default()
        };

        cx.open_window(options, |window, cx| {
            cx.new(|cx| RumarkWebApp::new(window, cx))
        })
        .expect("open window");
    };

    #[cfg(target_family = "wasm")]
    APPLICATION.with(|application| {
        *application.borrow_mut() = Some(app.run_embedded(launch));
    });
    #[cfg(not(target_family = "wasm"))]
    app.run(launch);
}

struct RumarkWebApp {
    input: Entity<InputState>,
    window_handle: AnyWindowHandle,
    mode: ViewMode,
    file_name: String,
    status: String,
    /// DOM 文本层开关：默认开启（预览可选中）；输入法异常时可关闭。
    dom_enabled: bool,
}

impl RumarkWebApp {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // 优先从 localStorage 恢复上次草稿
        let initial = load_draft().unwrap_or_else(|| SAMPLE_MD.to_string());
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).multi_line(true);
            state.set_value(&initial, window, cx);
            state
        });
        cx.subscribe(&input, |_this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                // 草稿自动保存
                let text = _this.input.read(cx).text().to_string();
                save_draft(&text);
                cx.notify();
            }
        })
        .detach();

        Self {
            input,
            window_handle: window.window_handle(),
            mode: ViewMode::Split,
            file_name: "untitled.md".to_string(),
            status: "ready".to_string(),
            dom_enabled: true,
        }
    }

    fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    fn open_file(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_family = "wasm")]
        {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                if let Some((name, text)) = web_file_picker().await {
                    if let Some(this) = this.upgrade() {
                        this.update(cx, |this, cx| {
                            let handle = this.window_handle;
                            let _ = cx.update_window(handle, |_, window, cx| {
                                this.input.update(cx, |input, cx| {
                                    input.set_value(&text, window, cx);
                                });
                            });
                            this.file_name = name;
                            this.status = "loaded".to_string();
                            cx.notify();
                        });
                    }
                }
            })
            .detach();
        }
        #[cfg(not(target_family = "wasm"))]
        {
            self.status = "error".to_string();
            cx.notify();
        }
    }

    fn download_file(&mut self, cx: &mut Context<Self>) {
        let markdown = self.input.read(cx).text().to_string();
        let name = self.file_name.clone();
        #[cfg(target_family = "wasm")]
        {
            web_download(&name, &markdown);
            self.status = "saved".to_string();
            cx.notify();
        }
        #[cfg(not(target_family = "wasm"))]
        {
            self.status = "error".to_string();
            let _ = (name, markdown);
            cx.notify();
        }
    }
}

impl Render for RumarkWebApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let i18n = cx.global::<I18nManager>().snapshot();
        let t = |key: &str| i18n.t(key, &[]);
        let brand = t("web_brand");
        let mode_split = t("web_mode_split");
        let mode_source = t("web_mode_source");
        let mode_preview = t("web_mode_preview");
        let open_label = t("web_open");
        let download_label = t("web_download");
        let editor_title = t("web_editor_pane");
        let preview_title = t("web_preview_pane");
        let lines_label = t("web_lines");
        let chars_label = t("web_chars");
        let status_text = t(&format!("web_status_{}", self.status));
        let theme_label = if cx.theme().is_dark() {
            t("web_theme_light")
        } else {
            t("web_theme_dark")
        };

        let dom_label = if self.dom_enabled {
            t("web_dom_on")
        } else {
            t("web_dom_off")
        };

        // 颜色跟随主题（含浅色/深色切换）
        let colors = &cx.theme().colors;
        let bg = colors.background;
        let fg = colors.foreground;
        let muted_fg = colors.muted_foreground;
        let border_color = colors.border;
        let preview_palette = PreviewPalette {
            fg,
            heading1: fg,
            heading2: fg,
            heading3: fg,
            heading4: fg,
            muted: muted_fg,
            code_bg: bg.opacity(0.6),
            code_fg: fg,
            border: border_color,
        };

        let markdown = self.input.read(cx).text().to_string();
        let line_count = markdown.lines().count();
        let char_count = markdown.chars().count();

        // 顶部工具栏：品牌 + 模式切换 + 打开/下载
        let toolbar = h_flex()
            .h(px(44.0))
            .flex_none()
            .px(px(16.0))
            .gap(px(12.0))
            .items_center()
            .border_b(px(1.0))
            .border_color(border_color)
            .child(div().text_size(px(16.0)).child(brand))
            .child(
                h_flex()
                    .gap(px(4.0))
                    .child(
                        mode_button("mode-split", mode_split, self.mode == ViewMode::Split)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_mode(ViewMode::Split, cx)),
                            ),
                    )
                    .child(
                        mode_button("mode-source", mode_source, self.mode == ViewMode::Source)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_mode(ViewMode::Source, cx)),
                            ),
                    )
                    .child(
                        mode_button("mode-preview", mode_preview, self.mode == ViewMode::Preview)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_mode(ViewMode::Preview, cx)),
                            ),
                    ),
            )
            .child(
                Button::new("web-open")
                    .ghost()
                    .small()
                    .label(open_label)
                    .on_click(cx.listener(|this, _, _, cx| this.open_file(cx))),
            )
            .child(
                Button::new("web-download")
                    .ghost()
                    .small()
                    .label(download_label)
                    .on_click(cx.listener(|this, _, _, cx| this.download_file(cx))),
            )
            .child(
                Button::new("web-theme-toggle")
                    .ghost()
                    .small()
                    .label(theme_label)
                    .on_click(cx.listener(|_, _, window, cx| {
                        let next = if cx.theme().is_dark() {
                            ThemeMode::Light
                        } else {
                            ThemeMode::Dark
                        };
                        Theme::change(next, Some(window), cx);
                    })),
            )
            .child(
                Button::new("web-dom-toggle")
                    .ghost()
                    .small()
                    .label(dom_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dom_enabled = !this.dom_enabled;
                        rgpui::set_dom_layer_enabled(this.dom_enabled);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .ml_auto()
                    .text_size(px(12.0))
                    .text_color(muted_fg)
                    .child(self.file_name.clone()),
            );

        // 主体：根据模式显示
        let source_pane = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .border_r(px(1.0))
            .border_color(border_color)
            .child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .text_color(colors.accent)
                    .child(editor_title),
            )
            .child(TextArea::new(&self.input).flex_1().min_h(px(0.0)));

        let preview_pane = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .text_color(colors.accent)
                    .child(preview_title),
            )
            .child(
                div()
                    .id("preview-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .px(px(20.0))
                    .pb(px(24.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(render_markdown(&markdown, &preview_palette)),
            );

        let body = match self.mode {
            ViewMode::Split => div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .child(source_pane)
                .child(preview_pane)
                .into_any_element(),
            ViewMode::Source => div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .child(source_pane)
                .into_any_element(),
            ViewMode::Preview => div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .child(preview_pane)
                .into_any_element(),
        };

        // 底部状态栏
        let statusbar = h_flex()
            .h(px(26.0))
            .flex_none()
            .px(px(12.0))
            .gap(px(16.0))
            .items_center()
            .border_t(px(1.0))
            .border_color(border_color)
            .text_size(px(11.0))
            .text_color(muted_fg)
            .child(status_text)
            .child(format!("{} {}", line_count, lines_label))
            .child(format!("{} {}", char_count, chars_label));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .child(toolbar)
            .child(body)
            .child(statusbar)
    }
}

fn mode_button(id: &'static str, label: String, active: bool) -> Button {
    let button = Button::new(id).small().label(label);
    if active {
        button.primary()
    } else {
        button.ghost()
    }
}

// ---------- 浏览器草稿存储（仅 wasm） ----------

const DRAFT_KEY: &str = "rumark-web-draft";

#[cfg(target_family = "wasm")]
fn load_draft() -> Option<String> {
    web_sys::window()?
        .local_storage()
        .ok()??
        .get_item(DRAFT_KEY)
        .ok()?
}

#[cfg(not(target_family = "wasm"))]
fn load_draft() -> Option<String> {
    None
}

#[cfg(target_family = "wasm")]
fn save_draft(text: &str) {
    if let Some(Some(storage)) = web_sys::window().map(|w| w.local_storage().ok()).flatten() {
        let _ = storage.set_item(DRAFT_KEY, text);
    }
}

#[cfg(not(target_family = "wasm"))]
fn save_draft(_text: &str) {}

// ---------- 浏览器文件读写（仅 wasm） ----------

#[cfg(target_family = "wasm")]
async fn web_file_picker() -> Option<(String, String)> {
    use wasm_bindgen::JsCast;
    use web_sys::{FileReader, HtmlInputElement};

    let document = web_sys::window()?.document()?;
    let input: HtmlInputElement = document.create_element("input").ok()?.dyn_into().ok()?;
    input.set_type("file");
    input.set_accept(".md,.markdown,.txt,text/markdown,text/plain");
    input.style().set_property("display", "none").ok()?;
    document.body()?.append_child(&input).ok()?;

    // 第一步：等待用户选择文件
    let (file_tx, file_rx) = futures::channel::oneshot::channel::<web_sys::File>();
    let on_change = wasm_bindgen::closure::Closure::once_into_js({
        let input = input.clone();
        move || {
            if let Some(file) = input.files().and_then(|files| files.get(0)) {
                let _ = file_tx.send(file);
            }
        }
    });
    input.set_onchange(Some(on_change.as_ref().unchecked_ref()));
    input.click();
    let file = file_rx.await.ok()?;
    input.remove();

    // 第二步：用 FileReader 读取文件内容（结果通过 onload 回调返回）
    let name = file.name();
    let reader = FileReader::new().ok()?;
    let (text_tx, text_rx) = futures::channel::oneshot::channel::<String>();
    let on_load = wasm_bindgen::closure::Closure::once_into_js({
        let reader = reader.clone();
        move || {
            if let Ok(result) = reader.result() {
                if let Some(text) = result.as_string() {
                    let _ = text_tx.send(text);
                }
            }
        }
    });
    reader.set_onload(Some(on_load.as_ref().unchecked_ref()));
    reader.read_as_text(&file).ok()?;
    let text = text_rx.await.ok()?;
    Some((name, text))
}

#[cfg(target_family = "wasm")]
fn web_download(name: &str, text: &str) {
    use wasm_bindgen::JsCast;
    use web_sys::{Blob, BlobPropertyBag, Url};

    let parts = js_sys::Array::new();
    parts.push(&js_sys::JsString::from(text));
    let bag = BlobPropertyBag::new();
    bag.set_type("text/markdown;charset=utf-8");
    if let Ok(blob) = Blob::new_with_str_sequence_and_options(&parts, &bag) {
        if let Ok(url) = Url::create_object_url_with_blob(&blob) {
            if let Some(document) = web_sys::window().and_then(|w| w.document()) {
                if let Ok(a) = document.create_element("a") {
                    a.set_attribute("href", &url).ok();
                    a.set_attribute("download", name).ok();
                    if let Some(node) = a.dyn_into::<web_sys::HtmlElement>().ok() {
                        node.click();
                    }
                }
            }
            let _ = Url::revoke_object_url(&url);
        }
    }
}

// ---------- Markdown 渲染 ----------

/// 预览区调色板：跟随当前主题，避免浅色模式下白字白底。
#[derive(Clone, Copy)]
struct PreviewPalette {
    fg: Hsla,
    heading1: Hsla,
    heading2: Hsla,
    heading3: Hsla,
    heading4: Hsla,
    muted: Hsla,
    code_bg: Hsla,
    code_fg: Hsla,
    border: Hsla,
}

/// 行内片段：保留加粗/斜体/行内代码的简单样式。
#[derive(Clone)]
struct InlineSpan {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
}

fn inline_element(span: &InlineSpan, palette: &PreviewPalette) -> AnyElement {
    let mut el = div().child(span.text.clone());
    if span.bold {
        el = el.font_weight(FontWeight::BOLD);
    }
    if span.italic {
        el = el.italic();
    }
    if span.code {
        el = el
            .text_color(palette.heading2)
            .bg(palette.code_bg)
            .px(px(2.0));
    }
    el.into_any_element()
}

fn inline_block(
    spans: Vec<InlineSpan>,
    size: f32,
    color: Hsla,
    palette: &PreviewPalette,
) -> AnyElement {
    let children = spans
        .iter()
        .map(|s| inline_element(s, palette))
        .collect::<Vec<_>>();
    div()
        .text_size(px(size))
        .text_color(color)
        .flex()
        .flex_wrap()
        .gap(px(1.0))
        .children(children)
        .into_any_element()
}

fn code_block_element(code: &str, palette: &PreviewPalette) -> AnyElement {
    div()
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .bg(palette.code_bg)
        .border(px(1.0))
        .border_color(palette.border)
        .rounded(px(6.0))
        .text_size(px(13.0))
        .text_color(palette.code_fg)
        .child(code.to_string())
        .into_any_element()
}

/// 把 Markdown 解析为 rgpui 元素（覆盖标题/段落/列表/代码块/分隔线/行内样式）。
fn render_markdown(md: &str, palette: &PreviewPalette) -> Vec<AnyElement> {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(md, opts);

    let mut blocks: Vec<AnyElement> = Vec::new();
    let mut spans: Vec<InlineSpan> = Vec::new();
    let mut bold = false;
    let mut italic = false;
    let mut heading: Option<HeadingLevel> = None;
    let mut code_block: Option<String> = None;
    let mut list_items: Vec<Vec<InlineSpan>> = Vec::new();

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                heading = Some(level);
                spans.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                let (size, color) = match heading.take().unwrap_or(HeadingLevel::H1) {
                    HeadingLevel::H1 => (28.0, palette.heading1),
                    HeadingLevel::H2 => (22.0, palette.heading2),
                    HeadingLevel::H3 => (18.0, palette.heading3),
                    HeadingLevel::H4 => (16.0, palette.heading4),
                    HeadingLevel::H5 | HeadingLevel::H6 => (14.0, palette.heading4),
                };
                if !spans.is_empty() {
                    blocks.push(inline_block(
                        std::mem::take(&mut spans),
                        size,
                        color,
                        palette,
                    ));
                }
            }
            Event::Start(Tag::Paragraph) => spans.clear(),
            Event::End(TagEnd::Paragraph) => {
                if !spans.is_empty() {
                    blocks.push(inline_block(
                        std::mem::take(&mut spans),
                        14.0,
                        palette.fg,
                        palette,
                    ));
                }
                spans.clear();
            }
            Event::Start(Tag::CodeBlock(_)) => code_block = Some(String::new()),
            Event::End(TagEnd::CodeBlock) => {
                if let Some(code) = code_block.take() {
                    blocks.push(code_block_element(&code, palette));
                }
            }
            Event::Start(Tag::List(_)) => list_items.clear(),
            Event::End(TagEnd::List(_)) => {
                let mut items = Vec::new();
                for item_spans in std::mem::take(&mut list_items) {
                    items.push(
                        h_flex()
                            .w_full()
                            .gap(px(8.0))
                            .items_start()
                            .child(div().text_color(palette.muted).child("•"))
                            .child(inline_block(item_spans, 14.0, palette.fg, palette))
                            .into_any_element(),
                    );
                }
                blocks.push(
                    v_flex()
                        .w_full()
                        .gap(px(4.0))
                        .children(items)
                        .into_any_element(),
                );
            }
            Event::Start(Tag::Item) => spans.clear(),
            Event::End(TagEnd::Item) => {
                if !spans.is_empty() {
                    list_items.push(std::mem::take(&mut spans));
                }
                spans.clear();
            }
            Event::Start(Tag::Strong) => bold = true,
            Event::End(TagEnd::Strong) => bold = false,
            Event::Start(Tag::Emphasis) => italic = true,
            Event::End(TagEnd::Emphasis) => italic = false,
            Event::Text(text) => {
                if let Some(code) = code_block.as_mut() {
                    code.push_str(&text);
                } else {
                    spans.push(InlineSpan {
                        text: text.to_string(),
                        bold,
                        italic,
                        code: false,
                    });
                }
            }
            Event::Code(text) => spans.push(InlineSpan {
                text: text.to_string(),
                bold,
                italic,
                code: true,
            }),
            Event::SoftBreak | Event::HardBreak => {
                if let Some(code) = code_block.as_mut() {
                    code.push('\n');
                } else {
                    spans.push(InlineSpan {
                        text: "\n".to_string(),
                        bold,
                        italic,
                        code: false,
                    });
                }
            }
            Event::Rule => {
                blocks.push(
                    div()
                        .w_full()
                        .h(px(1.0))
                        .bg(palette.border)
                        .into_any_element(),
                );
            }
            _ => {}
        }
    }

    if !spans.is_empty() {
        blocks.push(inline_block(
            std::mem::take(&mut spans),
            14.0,
            palette.fg,
            palette,
        ));
    }
    blocks
}
