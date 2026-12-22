//! Markdown 与可编辑 DOM 的双向转换。
//!
//! 解析时把每个 Markdown 块摊平成编辑区的一个 `data-block` 元素，块内用真实
//! `<strong>` / `<em>` / `<code>` / `<a>` 等元素表达行内样式；反向序列化时按同样
//! 的元素语义还原 Markdown。这样用户在编辑区看到的就是最终排版，而不是 Markdown 记号。

use std::cell::Cell;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use wasm_bindgen::{JsCast, JsValue, prelude::*};
use wasm_bindgen_futures::spawn_local;
use web_sys::{Document, Element, HtmlElement, Node};

use crate::web_editor::dom::{
    append, attr, clear, document, element, set_attr, strip_caret_pad, text, text_nodes,
};

// Mermaid 渲染器是独立 wasm chunk，第一次用到时才动态 import；主编辑器 wasm
// 不链接 mermaid-renderer，手机首屏不必下载整套解析器与布局器。
#[wasm_bindgen(module = "/mermaid-loader.js")]
extern "C" {
    #[wasm_bindgen(catch, js_name = "renderMermaid")]
    async fn render_mermaid_js(source: &str) -> Result<String, JsValue>;
}

thread_local! {
    static MERMAID_RENDER_SEQ: Cell<u64> = const { Cell::new(0) };
}

fn next_mermaid_render_id() -> u64 {
    MERMAID_RENDER_SEQ.with(|cell| {
        let next = cell.get().wrapping_add(1);
        cell.set(next);
        next
    })
}

/// 解析选项：与桌面端预览保持一致的 GFM 子集。
///
/// pulldown-cmark 0.13 的 `ENABLE_GFM` 只开启 blockquote 标签，表格、任务列表等
/// 需要单独开启，不能依赖该聚合开关。
fn parser_options() -> Options {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_GFM);
    options.insert(Options::ENABLE_MATH);
    options
}

/// 标题大纲条目：层级与纯文本标题。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
}

/// 从 Markdown 中提取标题，供大纲侧栏使用。
pub fn headings(md: &str) -> Vec<Heading> {
    let md = crate::front_matter::strip(md);
    let mut result = Vec::new();
    let mut current: Option<(u8, String)> = None;
    for event in Parser::new_ext(md, parser_options()) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                current = Some((heading_level(level), String::new()));
            }
            Event::Text(value) | Event::Code(value) => {
                if let Some((_, text)) = current.as_mut() {
                    text.push_str(&value);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, text)) = current.take() {
                    let text = text.trim().to_string();
                    if !text.is_empty() {
                        result.push(Heading { level, text });
                    }
                }
            }
            _ => {}
        }
    }
    result
}

/// 把 Markdown 解析成一组可编辑的块元素。
pub fn render(md: &str, editable: bool) -> Vec<HtmlElement> {
    let doc = crate::web_editor::dom::document();
    let mut builder = BlockBuilder::new(doc, editable);
    let body = if let Some(front) = crate::front_matter::split(md) {
        builder.front_matter(&front.raw);
        front.body
    } else {
        md
    };
    // `[[页面名]]` 先改写成 `wiki:` 链接交给 pulldown-cmark，序列化时再由 data-wiki 还原。
    let body = crate::wiki_link::rewrite_wiki_links_for_web(body);
    for event in Parser::new_ext(&body, parser_options()) {
        builder.handle(event);
    }
    let blocks = builder.finish();
    expand_toc_blocks(&blocks, &body);
    blocks
}

/// 把恰好为 `[TOC]` 的段落替换成标题目录（`data-toc` 保留标记供序列化还原）。
fn expand_toc_blocks(blocks: &[HtmlElement], body: &str) {
    let headings = headings(body);
    let entries = crate::toc::entries_from_headings(
        headings
            .iter()
            .map(|heading| (heading.level, heading.text.as_str())),
    );
    let doc = crate::web_editor::dom::document();
    for block in blocks {
        if attr(block, "data-block") != "paragraph"
            || !crate::toc::is_toc_marker(&block.text_content().unwrap_or_default())
        {
            continue;
        }
        set_attr(block, "data-toc", "1");
        clear(block);
        let toc = element(&doc, "div", "md-toc");
        for entry in &entries {
            let row = element(&doc, "div", "md-toc-entry");
            set_attr(&row, "data-level", &entry.level.to_string());
            row.set_text_content(Some(&entry.text));
            append(&toc, &row);
        }
        append(block, &toc);
    }
}

/// 刷新单个 Mermaid 代码块；非 Mermaid 块直接忽略。
///
/// 渲染在 JS 侧按需加载的独立 wasm chunk 中完成，不能同步返回。这里给每次请求
/// 分配递增 id，异步结果回来时只认最后一次，避免快速输入时旧结果覆盖新预览。
pub fn refresh_mermaid_block(block: &Element) {
    if attr(block, "data-block") != "code"
        || !attr(block, "data-lang").eq_ignore_ascii_case("mermaid")
    {
        return;
    }
    if block
        .query_selector(".md-mermaid-preview")
        .ok()
        .flatten()
        .is_none()
    {
        upgrade_mermaid_block(block);
    }
    let Some(preview) = block.query_selector(".md-mermaid-preview").ok().flatten() else {
        return;
    };
    let source = mermaid_source_text(block);
    if source.trim().is_empty() {
        clear(&preview);
        set_attr(block, "data-mermaid-state", "ok");
        set_attr(&preview, "data-mermaid-state", "ok");
        return;
    }

    let render_id = next_mermaid_render_id();
    set_attr(block, "data-render-id", &render_id.to_string());
    set_attr(block, "data-mermaid-state", "loading");
    set_attr(&preview, "data-mermaid-state", "loading");
    clear(&preview);

    let block = block.clone();
    let preview = preview.clone();
    spawn_local(async move {
        let result = render_mermaid_js(&source).await;
        apply_mermaid_result(&block, &preview, render_id, result);
    });
}

fn apply_mermaid_result(
    block: &Element,
    preview: &Element,
    render_id: u64,
    result: Result<String, JsValue>,
) {
    if attr(block, "data-render-id").parse::<u64>().unwrap_or(0) != render_id {
        return;
    }
    match result {
        Ok(svg) => {
            preview.set_inner_html(&svg);
            set_attr(block, "data-mermaid-state", "ok");
            set_attr(preview, "data-mermaid-state", "ok");
        }
        Err(err) => {
            let message = js_error_message(&err);
            clear(preview);
            append(
                preview,
                &text(&document(), &format!("Mermaid 渲染失败：{message}")),
            );
            set_attr(block, "data-mermaid-state", "error");
            set_attr(preview, "data-mermaid-state", "error");
        }
    }
}

/// 动态 import 失败时 JS 抛出的通常是 Error 对象而不是字符串，单独取 message，
/// 避免页面上只显示「未知错误」而看不出是路径 / 网络 / 语法哪一类问题。
fn js_error_message(err: &JsValue) -> String {
    if let Some(message) = err.as_string() {
        return message;
    }
    if let Some(error) = err.dyn_ref::<js_sys::Error>() {
        return error.message().into();
    }
    js_sys::Reflect::get(err, &JsValue::from_str("message"))
        .ok()
        .and_then(|value| value.as_string())
        .unwrap_or_else(|| "未知错误".to_string())
}

/// 把普通代码块（例如输入 ```mermaid 后由快捷键生成的块）升级成
/// 「预览 + 可折叠源码」结构，同时保留原有源码文本。
fn upgrade_mermaid_block(block: &Element) {
    let doc = document();
    let classes = attr(block, "class");
    if !classes
        .split_whitespace()
        .any(|name| name == "md-mermaid-block")
    {
        set_attr(block, "class", format!("{classes} md-mermaid-block").trim());
    }
    set_attr(block, "contenteditable", "false");

    let raw = block.text_content().unwrap_or_default();
    let source: Element = block
        .query_selector("code")
        .ok()
        .flatten()
        .unwrap_or_else(|| element(&doc, "code", "").into());
    if source.text_content().unwrap_or_default().is_empty() && !raw.is_empty() {
        source.set_text_content(Some(&raw));
    }
    if let Some(parent) = source.parent_node() {
        let _ = parent.remove_child(&source);
    }
    clear(block);

    set_attr(&source, "class", "md-mermaid-source");
    // 只有实时编辑区允许改源码；预览 / 分栏预览保持只读。
    let editable = block.closest("#editor").ok().flatten().is_some();
    set_attr(
        &source,
        "contenteditable",
        if editable { "true" } else { "false" },
    );

    let preview = element(&doc, "div", "md-mermaid-preview");
    preview.set_content_editable("false");
    set_attr(&preview, "data-mermaid-state", "loading");
    append(block, &preview);

    let details = element(&doc, "details", "md-mermaid-source-wrap");
    details.set_content_editable("false");
    let summary = element(&doc, "summary", "");
    summary.set_text_content(Some("Mermaid 源码"));
    append(&details, &summary);
    append(&details, &source);
    append(block, &details);
}

fn mermaid_source_text(block: &Element) -> String {
    block
        .query_selector(".md-mermaid-source")
        .ok()
        .flatten()
        .or_else(|| block.query_selector("code").ok().flatten())
        .and_then(|code| code.text_content())
        .unwrap_or_default()
}

struct BlockBuilder {
    doc: Document,
    editable: bool,
    blocks: Vec<HtmlElement>,
    current: Option<HtmlElement>,
    inline_stack: Vec<HtmlElement>,
    list_stack: Vec<u64>,
    list_counters: Vec<u64>,
    quote_depth: usize,
    code_target: Option<HtmlElement>,
    table: Option<HtmlElement>,
    table_row: Option<HtmlElement>,
    table_cell: Option<HtmlElement>,
    table_alignments: Vec<Alignment>,
    table_cell_index: usize,
    table_head: bool,
    image: Option<(HtmlElement, String)>,
    checked: Option<bool>,
}

impl BlockBuilder {
    fn new(doc: Document, editable: bool) -> Self {
        Self {
            doc,
            editable,
            blocks: Vec::new(),
            current: None,
            inline_stack: Vec::new(),
            list_stack: Vec::new(),
            list_counters: Vec::new(),
            quote_depth: 0,
            code_target: None,
            table: None,
            table_row: None,
            table_cell: None,
            table_alignments: Vec::new(),
            table_cell_index: 0,
            table_head: false,
            image: None,
            checked: None,
        }
    }

    fn handle(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(value) => {
                if let Some((_, alt)) = self.image.as_mut() {
                    alt.push_str(&value);
                } else {
                    self.append_text(&value);
                }
            }
            Event::Code(value) => {
                if self.image.is_some() {
                    return;
                }
                self.push_inline("code", "md-code");
                self.append_text(&value);
                self.inline_stack.pop();
            }
            Event::InlineMath(value) => self.math(value.as_ref(), false),
            Event::DisplayMath(value) => self.math(value.as_ref(), true),
            Event::SoftBreak => {
                if self.code_target.is_none() {
                    self.append_node(&text(&self.doc, "\n"));
                }
            }
            Event::HardBreak => {
                if self.code_target.is_none() {
                    self.append_node(&self.doc.create_element("br").expect("创建 br 失败").into());
                }
            }
            Event::TaskListMarker(checked) => self.checked = Some(checked),
            Event::Html(value) | Event::InlineHtml(value) => self.append_text(&value),
            Event::FootnoteReference(value) => self.append_text(&format!("[^{value}]")),
            Event::Rule => self.rule(),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.begin_block("p", "paragraph"),
            Tag::Heading { level, .. } => {
                let level = heading_level(level);
                let block = self.make_block(&format!("h{level}"), "heading");
                set_attr(&block, "data-level", &level.to_string());
                self.current = Some(block);
            }
            Tag::BlockQuote(_) => self.quote_depth += 1,
            Tag::List(start) => {
                // pulldown-cmark 用 None 表示无序列表；以 0 占位区别于有序列表的起始序号。
                let first = start.unwrap_or(0);
                self.list_counters.push(first);
                self.list_stack.push(first);
            }
            Tag::Item => {
                let ordered = self.list_stack.last().copied().is_some_and(|n| n > 0);
                let number = self.list_counters.last_mut().map(|n| {
                    let current = *n;
                    *n += 1;
                    current
                });
                let block = self.make_block("div", "list");
                set_attr(
                    &block,
                    "data-list",
                    if ordered { "ordered" } else { "bullet" },
                );
                set_attr(
                    &block,
                    "data-indent",
                    &(self.list_stack.len() - 1).to_string(),
                );
                if let Some(number) = number {
                    set_attr(&block, "data-number", &number.to_string());
                }
                self.current = Some(block);
            }
            Tag::CodeBlock(kind) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(value) => value.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                let mermaid = lang.eq_ignore_ascii_case("mermaid");
                let block = self.make_block("pre", "code");
                block.set_class_name(if mermaid {
                    "md-block md-code-block md-mermaid-block"
                } else {
                    "md-block md-code-block"
                });
                set_attr(&block, "data-lang", &lang);

                let code = element(
                    &self.doc,
                    "code",
                    if mermaid { "md-mermaid-source" } else { "" },
                );
                code.set_content_editable(if self.editable { "true" } else { "false" });

                if mermaid {
                    // 预览与源码分开：源码仍是唯一的 Markdown 数据源，SVG 只挂在
                    // 预览容器里，避免 text_content 把 SVG 文本写回代码块。
                    block.set_content_editable("false");
                    let preview = element(&self.doc, "div", "md-mermaid-preview");
                    preview.set_content_editable("false");
                    set_attr(&preview, "data-mermaid-state", "loading");
                    append(&block, &preview);

                    let details = element(&self.doc, "details", "md-mermaid-source-wrap");
                    details.set_content_editable("false");
                    let summary = element(&self.doc, "summary", "");
                    summary.set_text_content(Some("Mermaid 源码"));
                    append(&details, &summary);
                    append(&details, &code);
                    append(&block, &details);
                } else {
                    append(&block, &code);
                }

                self.code_target = Some(code);
                self.current = Some(block);
            }
            Tag::Table(alignments) => {
                self.table_alignments = alignments;
                let block = self.make_block("div", "table");
                block.set_class_name("md-block md-table-block");
                let table = element(&self.doc, "table", "md-table");
                let tbody = element(&self.doc, "tbody", "");
                append(&table, &tbody);
                append(&block, &table);
                self.table = Some(tbody);
                self.current = Some(block);
            }
            Tag::TableHead => {
                self.table_head = true;
                self.table_row = Some(element(&self.doc, "tr", ""));
                self.table_cell_index = 0;
            }
            Tag::TableRow => {
                self.table_row = Some(element(&self.doc, "tr", ""));
                self.table_cell_index = 0;
            }
            Tag::TableCell => {
                let tag = if self.table_head { "th" } else { "td" };
                let cell = element(&self.doc, tag, "");
                cell.set_content_editable(if self.editable { "true" } else { "false" });
                if let Some(alignment) = self.table_alignments.get(self.table_cell_index).copied() {
                    set_attr(&cell, "data-align", alignment_class(alignment));
                }
                self.table_cell_index += 1;
                self.table_cell = Some(cell);
            }
            Tag::Emphasis => self.push_inline("em", "md-emphasis"),
            Tag::Strong => self.push_inline("strong", "md-strong"),
            Tag::Strikethrough => self.push_inline("del", "md-strike"),
            Tag::Superscript => self.push_inline("sup", "md-superscript"),
            Tag::Subscript => self.push_inline("sub", "md-subscript"),
            Tag::Link { dest_url, .. } => {
                let link = element(&self.doc, "a", "md-link");
                set_attr(&link, "href", &dest_url);
                set_attr(&link, "data-href", &dest_url);
                if let Some(target) = crate::wiki_link::wiki_target_from_open_target(&dest_url) {
                    // 双向链接：保留原页面名，供点击跳转与序列化还原 `[[页面名]]`。
                    set_attr(
                        &link,
                        "data-wiki",
                        &crate::wiki_link::unescape_wiki_dest(target),
                    );
                    link.set_class_name("md-link md-wiki-link");
                }
                self.push_inline_element(link);
            }
            Tag::Image { dest_url, .. } => {
                let image = element(&self.doc, "span", "md-image");
                set_attr(&image, "data-src", &dest_url);
                image.set_content_editable("false");
                if loadable_image_source(&dest_url) {
                    // data URI / http(s) / blob：浏览器可直接加载，渲染真实图片。
                    let img = element(&self.doc, "img", "");
                    set_attr(&img, "src", &dest_url);
                    set_attr(&img, "alt", "");
                    img.set_attribute("loading", "lazy").ok();
                    append(&image, &img);
                } else {
                    // 本地相对路径：浏览器沙箱读不到本机文件，显示占位提示，
                    // data-src 仍保留原路径，序列化往返不丢失。
                    let label = format!("图片: {}", image_label(&dest_url));
                    append(&image, &text(&self.doc, &label));
                }
                self.append_node(&image);
                self.image = Some((image, String::new()));
            }
            Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::HtmlBlock
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Heading(_) => self.finish_block(),
            TagEnd::BlockQuote(_) => self.quote_depth = self.quote_depth.saturating_sub(1),
            TagEnd::List(_) => {
                self.list_stack.pop();
                self.list_counters.pop();
            }
            TagEnd::Item => self.finish_block(),
            TagEnd::CodeBlock => {
                if let Some(block) = self.current.as_ref() {
                    refresh_mermaid_block(block);
                }
                self.code_target = None;
                self.finish_block();
            }
            TagEnd::Table => {
                self.table = None;
                self.table_alignments.clear();
                self.finish_block();
            }
            TagEnd::TableHead => {
                if let (Some(body), Some(row)) = (self.table.as_ref(), self.table_row.take()) {
                    append(body, &row);
                }
                self.table_head = false;
            }
            TagEnd::TableRow => {
                if let (Some(body), Some(row)) = (self.table.as_ref(), self.table_row.take()) {
                    append(body, &row);
                }
            }
            TagEnd::TableCell => {
                if let (Some(row), Some(cell)) = (self.table_row.as_ref(), self.table_cell.take()) {
                    // 空单元格补一个空文本节点：contenteditable 的 td 内没有文本节点时
                    // 光标没有行盒落脚，会溢出单元格；空文本节点序列化仍是空串，不影响往返。
                    if cell.first_child().is_none() {
                        append(&cell, &text(&self.doc, ""));
                    }
                    append(row, &cell);
                }
            }
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Superscript
            | TagEnd::Subscript => {
                self.inline_stack.pop();
            }
            TagEnd::Image => {
                if let Some((image, alt)) = self.image.take() {
                    set_attr(&image, "data-alt", &alt);
                    // 真实图片同步 alt 文本；本地占位只保留 data-alt 供序列化。
                    if let Some(img) = image.query_selector("img").ok().flatten() {
                        set_attr(&img, "alt", &alt);
                    }
                }
            }
            TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::HtmlBlock
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn begin_block(&mut self, tag: &str, kind: &str) {
        self.current = Some(self.make_block(tag, kind));
    }

    fn make_block(&self, tag: &str, kind: &str) -> HtmlElement {
        let block = element(&self.doc, tag, "md-block");
        set_attr(&block, "data-block", kind);
        if self.quote_depth > 0 {
            set_attr(&block, "data-quote", &self.quote_depth.to_string());
        }
        if matches!(kind, "paragraph" | "heading" | "list") || (kind == "code" && self.editable) {
            block.set_content_editable(if self.editable { "true" } else { "false" });
            block.set_spellcheck(false);
        }
        block
    }

    /// 构造 Front Matter 元数据块：`<pre><code>` 内为原文，与代码块一样可直接编辑。
    fn front_matter(&mut self, raw: &str) {
        let block = self.make_block("pre", "front-matter");
        block.set_class_name("md-block md-front-matter");
        let code = element(&self.doc, "code", "md-front-matter-source");
        code.set_content_editable(if self.editable { "true" } else { "false" });
        code.set_spellcheck(false);
        append(&code, &text(&self.doc, raw));
        append(&block, &code);
        self.blocks.push(block);
    }

    fn finish_block(&mut self) {
        if let Some(block) = self.current.take() {
            if let Some(checked) = self.checked.take() {
                set_attr(&block, "data-checked", if checked { "1" } else { "0" });
                let check = element(&self.doc, "span", "md-check");
                check.set_content_editable("false");
                if let Some(first) = block.first_child() {
                    let _ = block.insert_before(&check, Some(&first));
                } else {
                    append(&block, &check);
                }
            }
            // 空块补一个文本节点，让 set_caret 落在文本里而不是行首装饰（圆点/勾选框）前。
            if text_nodes(&block).is_empty() {
                append(&block, &text(&self.doc, ""));
            }
            self.blocks.push(block);
        }
        self.inline_stack.clear();
    }

    fn push_inline(&mut self, tag: &str, class: &str) {
        let el = element(&self.doc, tag, class);
        self.push_inline_element(el);
    }

    fn push_inline_element(&mut self, el: HtmlElement) {
        self.append_node(&el);
        self.inline_stack.push(el);
    }

    fn math(&mut self, value: &str, display: bool) {
        let el = element(&self.doc, "span", "md-math");
        set_attr(&el, "data-math", if display { "display" } else { "inline" });
        self.append_node(&el);
        append(&el, &text(&self.doc, value));
    }

    fn append_text(&mut self, value: &str) {
        let node = text(&self.doc, value);
        self.append_node(&node);
    }

    fn append_node(&mut self, node: &Node) {
        if let Some(code) = self.code_target.as_ref() {
            append(code, node);
            return;
        }
        if let Some(cell) = self.table_cell.as_ref() {
            append(cell, node);
            return;
        }
        if let Some(inline) = self.inline_stack.last() {
            append(inline, node);
            return;
        }
        if let Some(current) = self.current.as_ref() {
            append(current, node);
        }
    }

    fn rule(&mut self) {
        let block = self.make_block("hr", "rule");
        block.set_content_editable("false");
        self.blocks.push(block);
    }

    fn finish(mut self) -> Vec<HtmlElement> {
        if self.current.is_some() {
            self.finish_block();
        }
        self.blocks
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn alignment_class(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::None => "",
        Alignment::Left => "left",
        Alignment::Center => "center",
        Alignment::Right => "right",
    }
}

/// 把编辑区 DOM 反向序列化为 Markdown。
pub fn to_markdown(root: &Element) -> String {
    let mut out = String::new();
    let mut counters: Vec<u64> = Vec::new();
    let mut previous: Option<String> = None;
    let mut child = root.first_child();
    while let Some(node) = child {
        if let Some(el) = node.dyn_ref::<Element>() {
            let kind = attr(el, "data-block");
            let block = block_to_markdown(el, &mut counters);
            if !block.is_empty() {
                if let Some(prev_kind) = &previous {
                    // 表格必须与前一个块空一行，否则再次解析时会被当成普通段落；
                    // Front Matter 与正文之间同样保留标准空行。
                    let need_blank = kind == "table"
                        || prev_kind == "table"
                        || kind == "front-matter"
                        || prev_kind == "front-matter";
                    out.push('\n');
                    if need_blank {
                        out.push('\n');
                    }
                }
                out.push_str(&block);
                previous = Some(kind);
            }
        }
        child = node.next_sibling();
    }
    out
}

fn block_to_markdown(el: &Element, counters: &mut Vec<u64>) -> String {
    let kind = attr(el, "data-block");
    let quote = attr(el, "data-quote").parse::<usize>().unwrap_or(0);
    let prefix = "> ".repeat(quote);
    match kind.as_str() {
        "heading" => {
            let level = attr(el, "data-level")
                .parse::<usize>()
                .unwrap_or(1)
                .clamp(1, 6);
            format!(
                "{prefix}{} {}",
                "#".repeat(level),
                inline_to_markdown(el, false)
            )
        }
        "paragraph" => {
            if attr(el, "data-toc") == "1" {
                // 目录块渲染成标题列表，但源码始终保留 `[TOC]` 标记本身。
                format!("{prefix}[TOC]")
            } else {
                format!("{prefix}{}", inline_to_markdown(el, false))
            }
        }
        "list" => {
            let indent = attr(el, "data-indent").parse::<usize>().unwrap_or(0);
            while counters.len() <= indent {
                counters.push(1);
            }
            let marker = if attr(el, "data-list") == "ordered" {
                let number = attr(el, "data-number")
                    .parse::<u64>()
                    .unwrap_or(counters[indent]);
                counters[indent] = number + 1;
                format!("{number}. ")
            } else {
                counters[indent] = 1;
                "- ".to_string()
            };
            let task = match attr(el, "data-checked").as_str() {
                "1" => Some("[x] "),
                "0" => Some("[ ] "),
                _ => None,
            };
            format!(
                "{prefix}{}{}{}{}",
                "  ".repeat(indent),
                marker,
                task.unwrap_or(""),
                inline_to_markdown(el, false)
            )
        }
        "code" => {
            let lang = attr(el, "data-lang");
            // Mermaid 块里同时有 SVG 预览和源码：只读源码容器，避免把 SVG 文本
            // （节点名、标签文字等）写回 Markdown。普通代码块同样优先取 <code>。
            let code = el
                .query_selector(".md-mermaid-source")
                .ok()
                .flatten()
                .or_else(|| el.query_selector("code").ok().flatten())
                .and_then(|code| code.text_content())
                .unwrap_or_else(|| el.text_content().unwrap_or_default());
            format!("{prefix}```{lang}\n{code}\n```")
        }
        "rule" => format!("{prefix}---"),
        "front-matter" => el
            .query_selector(".md-front-matter-source")
            .ok()
            .flatten()
            .or_else(|| el.query_selector("code").ok().flatten())
            .and_then(|code| code.text_content())
            .unwrap_or_else(|| el.text_content().unwrap_or_default()),
        "table" => table_to_markdown(el, &prefix),
        _ => format!("{prefix}{}", inline_to_markdown(el, false)),
    }
}

fn table_to_markdown(el: &Element, prefix: &str) -> String {
    let Some(table) = el.query_selector("table").ok().flatten() else {
        return String::new();
    };
    let mut rows = Vec::new();
    let mut alignments = Vec::new();
    let mut node = table.first_child();
    while let Some(current) = node {
        if current
            .dyn_ref::<Element>()
            .is_some_and(|row| row.tag_name() == "TBODY")
        {
            let mut row_node = current.first_child();
            while let Some(row) = row_node {
                if let Some(row_el) = row.dyn_ref::<Element>()
                    && row_el.tag_name() == "TR"
                {
                    let mut cells = Vec::new();
                    let mut cell_node = row.first_child();
                    while let Some(cell) = cell_node {
                        if let Some(cell_el) = cell.dyn_ref::<Element>() {
                            let value = inline_to_markdown(cell_el, false)
                                .replace('|', "\\|")
                                .trim()
                                .to_string();
                            cells.push(value);
                            if cell_el.tag_name() == "TH" {
                                alignments.push(match attr(cell_el, "data-align").as_str() {
                                    "left" => ":---",
                                    "right" => "---:",
                                    "center" => ":---:",
                                    _ => "---",
                                });
                            }
                        }
                        cell_node = cell.next_sibling();
                    }
                    rows.push(format!("| {} |", cells.join(" | ")));
                }
                row_node = row.next_sibling();
            }
        }
        node = current.next_sibling();
    }
    if rows.is_empty() {
        return String::new();
    }
    let divider = format!("| {} |", alignments.join(" | "));
    let mut result = vec![rows[0].clone(), divider];
    result.extend(rows.iter().skip(1).cloned());
    result
        .iter()
        .map(|row| format!("{prefix}{row}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 递归序列化行内元素。
pub fn inline_to_markdown(node: &Node, code_mode: bool) -> String {
    if node.node_type() == Node::TEXT_NODE {
        let value = strip_caret_pad(&node.text_content().unwrap_or_default());
        return if code_mode {
            escape_code(&value)
        } else {
            escape_inline(&value)
        };
    }
    let Some(el) = node.dyn_ref::<Element>() else {
        return String::new();
    };
    match el.tag_name().as_str() {
        "BR" => return "  \n".to_string(),
        "IMG" => {
            let src = attr(el, "data-src");
            let alt = attr(el, "data-alt");
            return format!("![{alt}]({src})");
        }
        _ => {}
    }
    if el.class_name().contains("md-check") {
        return String::new();
    }
    if el.class_name().contains("md-image") {
        let src = attr(el, "data-src");
        let alt = attr(el, "data-alt");
        return format!("![{alt}]({src})");
    }
    if el.class_name().contains("md-math") {
        let value = el.text_content().unwrap_or_default();
        return if attr(el, "data-math") == "display" {
            format!("$${value}$$")
        } else {
            format!("${value}$")
        };
    }

    let children = |code: bool| -> String {
        let mut out = String::new();
        let mut child = el.first_child();
        while let Some(node) = child {
            out.push_str(&inline_to_markdown(&node, code));
            child = node.next_sibling();
        }
        out
    };

    match el.tag_name().as_str() {
        "STRONG" | "B" => format!("**{}**", children(code_mode)),
        "EM" | "I" => format!("*{}*", children(code_mode)),
        "DEL" | "S" => format!("~~{}~~", children(code_mode)),
        "SUP" => format!("^{}^", children(code_mode)),
        "SUB" => format!("~{}~", children(code_mode)),
        "CODE" => {
            let value = children(true);
            if value.contains('`') {
                format!("`` {value} ``")
            } else {
                format!("`{value}`")
            }
        }
        "A" => {
            let wiki = attr(el, "data-wiki");
            if !wiki.is_empty() {
                // 双向链接还原为 `[[页面名]]`，不走普通链接的 `[文本](地址)`。
                return format!("[[{wiki}]]");
            }
            let label = children(code_mode);
            let href = attr(el, "data-href");
            if href.is_empty() {
                label
            } else {
                format!("[{label}]({href})")
            }
        }
        _ => children(code_mode),
    }
}

fn escape_inline(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '~' | '#' | '|' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn escape_code(value: &str) -> String {
    value.replace('`', "\\`")
}

/// 浏览器可直接加载的图片来源：内嵌 data URI、网络地址与 blob URL。
///
/// 本地相对路径（如 `./image.png`）在浏览器沙箱里读不到本机文件，
/// 不走真实 `<img>`，改用占位提示，避免加载失败留下破图图标。
fn loadable_image_source(source: &str) -> bool {
    let lower = source.trim().to_ascii_lowercase();
    ["data:image/", "http://", "https://", "blob:"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// 本地图片占位的简短标签：取路径最后一段文件名，避免整条长路径撑破布局。
fn image_label(source: &str) -> String {
    let name = source.rsplit(['/', '\\']).next().unwrap_or(source);
    if name.is_empty() {
        "本地图片".to_string()
    } else {
        name.to_string()
    }
}

/// 把当前 Markdown 渲染成独立 HTML 文档（内嵌样式，导出用）。
///
/// 只输出正文：Front Matter 是文档元数据，不进入导出结果。
pub fn standalone_html(markdown: &str, title: &str) -> String {
    let markdown = crate::front_matter::strip(markdown);
    let container = element(&document(), "div", "");
    for block in render(markdown, false) {
        append(&container, &block);
    }
    crate::export::standalone_html_document(&container.inner_html(), title)
}

/// 清空容器并渲染给定 Markdown。
pub fn render_into(root: &Element, md: &str, editable: bool) {
    clear(root);
    for block in render(md, editable) {
        append(root, &block);
    }
}
