//! Word（DOCX）导入转 Markdown：桌面与 Web 共用的纯 Rust 转换器。
//!
//! 只依赖纯 Rust 的 ZIP（deflate）与 XML 解析，读取 `word/document.xml` 及样式、编号、关系与内嵌图片，
//! 先生成语义 HTML，再复用 `super::html_to_markdown` 输出 CommonMark / GFM。
//! 支持标题、段落、行内样式、超链接、图片（内嵌为 data URI）、有序 / 无序与嵌套列表、
//! 任务列表、表格、引用、代码块与分隔线；不修改原始 `.docx` 文件。

use std::collections::HashMap;
use std::io::{Cursor, Read, Seek};
use std::path::Path;

use roxmltree::{Document, Node};
use zip::ZipArchive;

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const MAX_XML_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: usize = 24 * 1024 * 1024;

/// 把 DOCX 字节流转换为 Markdown；不是合法 DOCX 或正文为空时返回 `None`。
pub(crate) fn docx_to_markdown(bytes: &[u8]) -> Option<String> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).ok()?;
    let document_xml = read_zip_entry(&mut archive, "word/document.xml", MAX_XML_BYTES)?;
    let styles_xml =
        read_zip_entry(&mut archive, "word/styles.xml", MAX_XML_BYTES).unwrap_or_default();
    let numbering_xml =
        read_zip_entry(&mut archive, "word/numbering.xml", MAX_XML_BYTES).unwrap_or_default();
    let rels_xml = read_zip_entry(&mut archive, "word/_rels/document.xml.rels", MAX_XML_BYTES)
        .unwrap_or_default();
    let document_xml = String::from_utf8_lossy(&document_xml).into_owned();
    let styles_xml = String::from_utf8_lossy(&styles_xml).into_owned();
    let numbering_xml = String::from_utf8_lossy(&numbering_xml).into_owned();
    let rels_xml = String::from_utf8_lossy(&rels_xml).into_owned();
    let document = Document::parse(&document_xml).ok()?;
    let body = document.descendants().find(|node| is_w(node, "body"))?;

    let mut context = Context {
        archive,
        rels: parse_relationships(&rels_xml),
        styles: parse_styles(&styles_xml),
        numbering: parse_numbering(&numbering_xml),
        image_budget: MAX_TOTAL_IMAGE_BYTES,
    };
    let mut html = String::new();
    let mut lists = Vec::new();
    render_body_blocks(body, &mut context, &mut lists, &mut html);
    close_all_lists(&mut lists, &mut html);

    let markdown = super::html_to_markdown(&html);
    if markdown.trim().is_empty() {
        None
    } else {
        Some(markdown)
    }
}

struct Context<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    rels: HashMap<String, (String, String)>,
    styles: HashMap<String, StyleInfo>,
    numbering: Numbering,
    image_budget: usize,
}

#[derive(Default, Clone)]
struct StyleInfo {
    heading: Option<u8>,
    blockquote: bool,
    code_block: bool,
    code_run: bool,
    numbering: Option<(usize, usize)>,
}

#[derive(Default)]
struct Numbering {
    abstract_levels: HashMap<(usize, usize), LevelFormat>,
    num_to_abstract: HashMap<usize, usize>,
    overrides: HashMap<(usize, usize), LevelFormat>,
}

#[derive(Clone, Copy)]
struct LevelFormat {
    ordered: bool,
    start: usize,
}

/// 当前打开的一层列表；`ilvl` 对应 Word 的 0 级嵌套深度。
struct ListLevel {
    ilvl: usize,
    num_id: usize,
    ordered: bool,
}

fn read_zip_entry<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Option<Vec<u8>> {
    let entry = archive.by_name(name).ok()?;
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    Some(bytes)
}

fn is_w(node: &Node, name: &str) -> bool {
    node.tag_name().name() == name && node.tag_name().namespace().is_none_or(|ns| ns == W_NS)
}

fn w_attr<'a, 'd>(node: &Node<'a, 'd>, name: &str) -> Option<&'a str> {
    node.attribute((W_NS, name))
}

fn r_attr<'a, 'd>(node: &Node<'a, 'd>, name: &str) -> Option<&'a str> {
    node.attribute((R_NS, name))
}

fn is_on(val: Option<&str>) -> bool {
    val.is_none_or(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "none"
        )
    })
}

fn parse_relationships(xml: &str) -> HashMap<String, (String, String)> {
    let mut rels = HashMap::new();
    let Ok(doc) = Document::parse(xml) else {
        return rels;
    };
    for node in doc.descendants() {
        if node.tag_name().name() == "Relationship"
            && node.tag_name().namespace().is_none_or(|ns| ns == REL_NS)
            && let (Some(id), Some(target)) = (node.attribute("Id"), node.attribute("Target"))
        {
            rels.insert(
                id.to_string(),
                (
                    target.to_string(),
                    node.attribute("TargetMode").unwrap_or("").to_string(),
                ),
            );
        }
    }
    rels
}

fn parse_styles(xml: &str) -> HashMap<String, StyleInfo> {
    let mut styles = HashMap::new();
    let Ok(doc) = Document::parse(xml) else {
        return styles;
    };
    for style in doc.descendants() {
        if !is_w(&style, "style") {
            continue;
        }
        let Some(style_id) = w_attr(&style, "styleId") else {
            continue;
        };
        let style_type = w_attr(&style, "type").unwrap_or("");
        let name = style
            .children()
            .find(|node| is_w(node, "name"))
            .and_then(|node| w_attr(&node, "val"))
            .unwrap_or("")
            .to_ascii_lowercase();
        let lowered_id = style_id.to_ascii_lowercase();
        let outline = style
            .descendants()
            .find(|node| is_w(node, "outlineLvl"))
            .and_then(|node| w_attr(&node, "val"))
            .and_then(|val| val.parse::<u8>().ok());
        let mut info = StyleInfo {
            heading: outline
                .filter(|level| *level < 6)
                .map(|level| level + 1)
                .or_else(|| heading_from_name(&lowered_id).or_else(|| heading_from_name(&name))),
            blockquote: style_type == "paragraph"
                && (lowered_id.contains("quote") || name.contains("quote")),
            code_block: style_type == "paragraph"
                && (lowered_id.contains("preformatted")
                    || lowered_id.contains("codeblock")
                    || name.contains("preformatted")
                    || name.contains("code block")),
            code_run: style_type == "character"
                && (lowered_id.contains("code")
                    || lowered_id.contains("verbatim")
                    || name.contains("code")
                    || name.contains("verbatim")),
            numbering: direct_numbering(style),
        };
        // 字符样式可标记行内代码，段落样式不参与行内判定。
        if info.code_run && style_type != "character" {
            info.code_run = false;
        }
        styles.insert(style_id.to_string(), info);
    }
    styles
}

fn heading_from_name(name: &str) -> Option<u8> {
    if let Some(rest) = name.strip_prefix("heading ") {
        let digits = rest
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>();
        if let Ok(level) = digits.parse::<u8>()
            && (1..=6).contains(&level)
        {
            return Some(level);
        }
    }
    if let Some(rest) = name.strip_prefix("标题 ") {
        let digits = rest
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>();
        if let Ok(level) = digits.parse::<u8>()
            && (1..=6).contains(&level)
        {
            return Some(level);
        }
    }
    if name == "title" || name == "标题" {
        return Some(1);
    }
    if name == "subtitle" || name == "副标题" {
        return Some(2);
    }
    None
}

fn parse_numbering(xml: &str) -> Numbering {
    let mut numbering = Numbering::default();
    let Ok(doc) = Document::parse(xml) else {
        return numbering;
    };
    for abstract_num in doc.descendants() {
        if !is_w(&abstract_num, "abstractNum") {
            continue;
        }
        let Some(abstract_id) =
            w_attr(&abstract_num, "abstractNumId").and_then(|val| val.parse::<usize>().ok())
        else {
            continue;
        };
        for level in abstract_num.children().filter(|node| is_w(node, "lvl")) {
            let Some(ilvl) = w_attr(&level, "ilvl").and_then(|val| val.parse::<usize>().ok())
            else {
                continue;
            };
            let fmt = level
                .children()
                .find(|node| is_w(node, "numFmt"))
                .and_then(|node| w_attr(&node, "val"))
                .unwrap_or("bullet");
            let start = level
                .children()
                .find(|node| is_w(node, "start"))
                .and_then(|node| w_attr(&node, "val"))
                .and_then(|val| val.parse::<usize>().ok())
                .unwrap_or(1);
            numbering.abstract_levels.insert(
                (abstract_id, ilvl),
                LevelFormat {
                    ordered: !matches!(fmt, "bullet" | "none"),
                    start: start.max(1),
                },
            );
        }
    }
    for num in doc.descendants().filter(|node| is_w(node, "num")) {
        let (Some(num_id), Some(abstract_id)) = (
            w_attr(&num, "numId").and_then(|val| val.parse::<usize>().ok()),
            num.children()
                .find(|node| is_w(node, "abstractNumId"))
                .and_then(|node| w_attr(&node, "val"))
                .and_then(|val| val.parse::<usize>().ok()),
        ) else {
            continue;
        };
        numbering.num_to_abstract.insert(num_id, abstract_id);
        for override_node in num.children().filter(|node| is_w(node, "lvlOverride")) {
            let Some(ilvl) =
                w_attr(&override_node, "ilvl").and_then(|val| val.parse::<usize>().ok())
            else {
                continue;
            };
            let start = override_node
                .children()
                .find(|node| is_w(node, "startOverride"))
                .and_then(|node| w_attr(&node, "val"))
                .and_then(|val| val.parse::<usize>().ok());
            if let Some(mut format) = numbering
                .overrides
                .get(&(num_id, ilvl))
                .or_else(|| numbering.abstract_levels.get(&(abstract_id, ilvl)))
                .copied()
            {
                if let Some(start) = start {
                    format.start = start.max(1);
                }
                numbering.overrides.insert((num_id, ilvl), format);
            }
        }
    }
    numbering
}

impl Numbering {
    fn format(&self, num_id: usize, ilvl: usize) -> Option<LevelFormat> {
        if let Some(format) = self.overrides.get(&(num_id, ilvl)) {
            return Some(*format);
        }
        let abstract_id = *self.num_to_abstract.get(&num_id)?;
        self.abstract_levels.get(&(abstract_id, ilvl)).copied()
    }
}

fn direct_numbering(node: Node) -> Option<(usize, usize)> {
    let num_pr = node
        .children()
        .find(|child| is_w(child, "pPr"))
        .and_then(|p_pr| p_pr.children().find(|child| is_w(child, "numPr")))?;
    let num_id = num_pr
        .children()
        .find(|child| is_w(child, "numId"))
        .and_then(|child| w_attr(&child, "val"))
        .and_then(|val| val.parse::<usize>().ok())
        .filter(|id| *id != 0)?;
    let ilvl = num_pr
        .children()
        .find(|child| is_w(child, "ilvl"))
        .and_then(|child| w_attr(&child, "val"))
        .and_then(|val| val.parse::<usize>().ok())
        .unwrap_or(0);
    Some((num_id, ilvl))
}

fn effective_style<'a>(context: &'a Context, style_id: Option<&str>) -> Option<&'a StyleInfo> {
    context.styles.get(style_id?)
}

fn render_body_blocks(
    parent: Node,
    context: &mut Context,
    lists: &mut Vec<ListLevel>,
    html: &mut String,
) {
    for node in parent.children() {
        if is_w(&node, "p") {
            render_paragraph(node, context, lists, html);
        } else if is_w(&node, "tbl") {
            close_all_lists(lists, html);
            render_table(node, context, html);
        } else if is_w(&node, "sdt")
            && let Some(content) = node.children().find(|child| is_w(child, "sdtContent"))
        {
            render_body_blocks(content, context, lists, html);
        }
    }
}

fn close_top_list(lists: &mut Vec<ListLevel>, html: &mut String) {
    if let Some(level) = lists.pop() {
        html.push_str("</li>");
        html.push_str(if level.ordered { "</ol>\n" } else { "</ul>\n" });
    }
}

fn close_all_lists(lists: &mut Vec<ListLevel>, html: &mut String) {
    while !lists.is_empty() {
        close_top_list(lists, html);
    }
}

fn render_paragraph(
    paragraph: Node,
    context: &mut Context,
    lists: &mut Vec<ListLevel>,
    html: &mut String,
) {
    let style_id = paragraph
        .children()
        .find(|child| is_w(child, "pPr"))
        .and_then(|p_pr| p_pr.children().find(|child| is_w(child, "pStyle")))
        .and_then(|style| w_attr(&style, "val"));
    let style = effective_style(context, style_id);
    let outline_lvl = paragraph
        .children()
        .find(|child| is_w(child, "pPr"))
        .and_then(|p_pr| p_pr.children().find(|child| is_w(child, "outlineLvl")))
        .and_then(|node| w_attr(&node, "val"))
        .and_then(|val| val.parse::<u8>().ok())
        .filter(|level| *level < 6);
    let heading = outline_lvl
        .map(|level| level + 1)
        .or_else(|| style.and_then(|info| info.heading));
    let numbering = direct_numbering(paragraph).or_else(|| style.and_then(|info| info.numbering));

    if let Some((num_id, ilvl)) = numbering {
        let format = context
            .numbering
            .format(num_id, ilvl)
            .unwrap_or(LevelFormat {
                ordered: false,
                start: 1,
            });
        while lists.last().is_some_and(|level| level.ilvl > ilvl) {
            close_top_list(lists, html);
        }
        let same_level = lists
            .last()
            .is_some_and(|level| level.ilvl == ilvl && level.num_id == num_id);
        if same_level {
            html.push_str("</li>\n<li>");
        } else {
            while lists
                .last()
                .is_some_and(|level| level.ilvl >= ilvl || level.num_id != num_id)
            {
                close_top_list(lists, html);
            }
            if format.ordered && format.start > 1 {
                html.push_str(&format!("<ol start=\"{}\">\n", format.start));
            } else {
                html.push_str(if format.ordered { "<ol>\n" } else { "<ul>\n" });
            }
            lists.push(ListLevel {
                ilvl,
                num_id,
                ordered: format.ordered,
            });
            html.push_str("<li>");
        }
        render_list_item_content(paragraph, context, html);
        return;
    }

    close_all_lists(lists, html);
    if let Some(level) = heading {
        let text = inline_html_children(paragraph, context);
        if !text.trim().is_empty() {
            html.push_str(&format!("<h{level}>{text}</h{level}>\n"));
        }
        return;
    }
    if style.is_some_and(|info| info.code_block) {
        let code = plain_text_children(paragraph);
        if !code.trim().is_empty() {
            html.push_str("<pre><code>");
            push_escaped(html, &code);
            html.push_str("</code></pre>\n");
        }
        return;
    }
    if is_horizontal_rule(paragraph) {
        html.push_str("<hr>\n");
        return;
    }

    let blockquote = style.is_some_and(|info| info.blockquote);
    let text = inline_html_children(paragraph, context);
    if text.trim().is_empty() {
        return;
    }
    if blockquote {
        html.push_str("<blockquote><p>");
        html.push_str(&text);
        html.push_str("</p></blockquote>\n");
    } else {
        html.push_str("<p>");
        html.push_str(&text);
        html.push_str("</p>\n");
    }
}

/// 列表项开头可能带有 Wingdings 复选框符号，转换成 `<input type="checkbox">` 供 HTML 管线识别。
fn render_list_item_content(paragraph: Node, context: &mut Context, html: &mut String) {
    if let Some(checked) = first_checkbox_symbol(paragraph) {
        html.push_str(if checked {
            "<input type=\"checkbox\" checked>"
        } else {
            "<input type=\"checkbox\">"
        });
    }
    html.push_str(&inline_html_children(paragraph, context));
}

fn first_checkbox_symbol(node: Node) -> Option<bool> {
    for sym in node.descendants().filter(|child| is_w(child, "sym")) {
        let font = w_attr(&sym, "font").unwrap_or("").to_ascii_lowercase();
        let char_code = w_attr(&sym, "char").unwrap_or("").to_ascii_lowercase();
        if font.contains("wingdings") {
            match char_code.as_str() {
                "f052" | "0052" => return Some(true),
                "f0a3" | "00a3" => return Some(false),
                _ => {}
            }
        }
    }
    None
}

fn is_horizontal_rule(paragraph: Node) -> bool {
    paragraph
        .children()
        .find(|child| is_w(child, "pPr"))
        .and_then(|p_pr| p_pr.children().find(|child| is_w(child, "pBdr")))
        .is_some_and(|borders| {
            borders
                .children()
                .any(|edge| is_w(&edge, "bottom") || is_w(&edge, "top"))
        })
}

fn inline_html_children(parent: Node, context: &mut Context) -> String {
    let mut out = String::new();
    render_inline_children(parent, context, &mut out);
    out
}

fn render_inline_children(parent: Node, context: &mut Context, html: &mut String) {
    for node in parent.children() {
        if is_w(&node, "r")
            || is_w(&node, "hyperlink")
            || is_w(&node, "ins")
            || is_w(&node, "smartTag")
        {
            render_inline_node(node, context, html);
        } else if is_w(&node, "sdt") {
            if let Some(content) = node.children().find(|child| is_w(child, "sdtContent")) {
                render_inline_children(content, context, html);
            }
        } else if is_w(&node, "fldSimple") {
            render_inline_children(node, context, html);
        }
    }
}

fn render_inline_node(node: Node, context: &mut Context, html: &mut String) {
    if is_w(&node, "hyperlink") {
        let target = r_attr(&node, "id")
            .and_then(|id| context.rels.get(id))
            .map(|(target, _)| target.clone())
            .or_else(|| w_attr(&node, "anchor").map(|anchor| format!("#{anchor}")));
        if let Some(href) = target {
            html.push_str("<a href=\"");
            push_escaped(html, &href);
            html.push_str("\">");
            render_inline_children(node, context, html);
            html.push_str("</a>");
        } else {
            render_inline_children(node, context, html);
        }
        return;
    }
    if is_w(&node, "r") {
        let r_pr = node.children().find(|child| is_w(child, "rPr"));
        let run_style = r_pr
            .and_then(|pr| pr.children().find(|child| is_w(child, "rStyle")))
            .and_then(|style| w_attr(&style, "val"));
        let style_code = effective_style(context, run_style).is_some_and(|info| info.code_run);
        let flag = |name: &str| {
            r_pr.and_then(|pr| pr.children().find(|child| is_w(child, name)))
                .is_some_and(|elem| is_on(w_attr(&elem, "val")))
        };
        let bold = flag("b");
        let italic = flag("i");
        let strike = flag("strike") || flag("dstrike");
        let code = style_code
            || r_pr
                .and_then(|pr| pr.children().find(|child| is_w(child, "rFonts")))
                .and_then(|fonts| {
                    w_attr(&fonts, "ascii")
                        .or_else(|| w_attr(&fonts, "hAnsi"))
                        .or_else(|| w_attr(&fonts, "cs"))
                })
                .is_some_and(|font| {
                    let lower = font.to_ascii_lowercase();
                    lower.contains("consolas")
                        || lower.contains("courier")
                        || lower.contains("mono")
                });
        if bold {
            html.push_str("<strong>");
        }
        if italic {
            html.push_str("<em>");
        }
        if strike {
            html.push_str("<s>");
        }
        if code {
            html.push_str("<code>");
        }
        for child in node.children() {
            if is_w(&child, "t") {
                push_escaped(html, child.text().unwrap_or(""));
            } else if is_w(&child, "tab") {
                html.push('\t');
            } else if is_w(&child, "br") || is_w(&child, "cr") {
                html.push_str("<br>");
            } else if is_w(&child, "noBreakHyphen") {
                html.push('-');
            } else if is_w(&child, "drawing") || is_w(&child, "pict") || is_w(&child, "object") {
                render_image(child, context, html);
            }
        }
        if code {
            html.push_str("</code>");
        }
        if strike {
            html.push_str("</s>");
        }
        if italic {
            html.push_str("</em>");
        }
        if bold {
            html.push_str("</strong>");
        }
    } else if is_w(&node, "ins") || is_w(&node, "smartTag") {
        render_inline_children(node, context, html);
    }
}

fn plain_text_children(parent: Node) -> String {
    let mut out = String::new();
    collect_plain_text(parent, &mut out);
    out
}

fn collect_plain_text(parent: Node, out: &mut String) {
    for node in parent.children() {
        if is_w(&node, "t") {
            out.push_str(node.text().unwrap_or(""));
        } else if is_w(&node, "tab") {
            out.push('\t');
        } else if is_w(&node, "br") || is_w(&node, "cr") {
            out.push('\n');
        } else if !is_w(&node, "pPr") && !is_w(&node, "rPr") {
            collect_plain_text(node, out);
        }
    }
}

#[derive(Clone, Copy)]
enum CellAlign {
    Left,
    Center,
    Right,
}

fn render_table(table: Node, context: &mut Context, html: &mut String) {
    let mut rows = Vec::new();
    for row in table.children().filter(|node| is_w(node, "tr")) {
        let mut cells = Vec::new();
        for cell in row.children().filter(|node| is_w(node, "tc")) {
            let align = cell
                .children()
                .find(|node| is_w(node, "tcPr"))
                .and_then(|pr| pr.children().find(|node| is_w(node, "jc")))
                .and_then(|jc| w_attr(&jc, "val"))
                .and_then(|val| match val {
                    "center" => Some(CellAlign::Center),
                    "right" => Some(CellAlign::Right),
                    "left" => Some(CellAlign::Left),
                    _ => None,
                });
            let span = cell
                .children()
                .find(|node| is_w(node, "tcPr"))
                .and_then(|pr| pr.children().find(|node| is_w(node, "gridSpan")))
                .and_then(|span| w_attr(&span, "val"))
                .and_then(|val| val.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 16);
            let mut paragraphs = Vec::new();
            for child in cell.children() {
                if is_w(&child, "p") {
                    let text = inline_html_children(child, context);
                    if !text.trim().is_empty() {
                        paragraphs.push(text);
                    }
                } else if is_w(&child, "tbl") {
                    let mut nested = String::new();
                    render_table(child, context, &mut nested);
                    if !nested.trim().is_empty() {
                        paragraphs.push(nested.trim().to_string());
                    }
                }
            }
            let content = if paragraphs.is_empty() {
                String::new()
            } else {
                paragraphs.join("<br>")
            };
            for index in 0..span {
                cells.push((
                    if index == 0 {
                        content.clone()
                    } else {
                        String::new()
                    },
                    align,
                ));
            }
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return;
    }
    html.push_str("<table>\n");
    for (row_index, cells) in rows.iter().enumerate() {
        html.push_str("<tr>");
        for (content, align) in cells {
            let tag = if row_index == 0 { "th" } else { "td" };
            let align_attr = match align {
                Some(CellAlign::Left) => " align=\"left\"",
                Some(CellAlign::Center) => " align=\"center\"",
                Some(CellAlign::Right) => " align=\"right\"",
                None => "",
            };
            html.push_str(&format!("<{tag}{align_attr}>{content}</{tag}>"));
        }
        html.push_str("</tr>\n");
    }
    html.push_str("</table>\n");
}

fn render_image(node: Node, context: &mut Context, html: &mut String) {
    let mut rel_id = None;
    let mut alt = String::new();
    for descendant in node.descendants() {
        let name = descendant.tag_name().name();
        if name == "blip" {
            rel_id = r_attr(&descendant, "embed")
                .or_else(|| r_attr(&descendant, "link"))
                .map(str::to_string)
                .or(rel_id);
        } else if name == "imagedata" {
            rel_id = r_attr(&descendant, "id").map(str::to_string).or(rel_id);
        } else if (name == "docPr" || name == "shape")
            && let Some(description) = descendant
                .attribute("descr")
                .or_else(|| descendant.attribute("alt"))
                .or_else(|| descendant.attribute("title"))
                .filter(|text| !text.trim().is_empty())
        {
            alt = description.to_string();
        }
    }
    let Some(rel_id) = rel_id else {
        return;
    };
    let Some((target, mode)) = context.rels.get(&rel_id).cloned() else {
        return;
    };
    let src = if mode.eq_ignore_ascii_case("External") {
        target
    } else {
        let Some(part) = resolve_word_part(&target) else {
            return;
        };
        let Some(mime) = mime_from_image_part(&part) else {
            return;
        };
        let Ok(entry) = context.archive.by_name(&part) else {
            return;
        };
        let mut bytes = Vec::new();
        let remaining = MAX_IMAGE_BYTES.min(context.image_budget);
        if entry
            .take(remaining as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() > remaining
            || bytes.is_empty()
        {
            return;
        }
        context.image_budget -= bytes.len();
        format!("data:{mime};base64,{}", base64_encode(&bytes))
    };
    html.push_str("<img src=\"");
    push_escaped(html, &src);
    html.push_str("\" alt=\"");
    push_escaped(html, &alt);
    html.push_str("\">");
}

fn resolve_word_part(target: &str) -> Option<String> {
    let trimmed = target.trim();
    let mut parts: Vec<&str> = if trimmed.starts_with('/') {
        Vec::new()
    } else {
        vec!["word"]
    };
    for segment in trimmed.trim_start_matches('/').split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(segment),
        }
    }
    if parts.len() < 2 {
        return None;
    }
    Some(parts.join("/"))
}

fn mime_from_image_part(part: &str) -> Option<&'static str> {
    let extension = Path::new(part)
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())?;
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "tif" | "tiff" => Some("image/tiff"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        _ => None,
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn push_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::docx_to_markdown;

    fn make_docx(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, content) in parts {
                zip.start_file(*name, options).expect("开始写入条目");
                zip.write_all(content.as_bytes()).expect("写入条目内容");
            }
            zip.finish().expect("结束写入 zip");
        }
        cursor.into_inner()
    }

    fn wrap_body(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>{body}</w:body>
</w:document>"#
        )
    }

    fn paragraph(text: &str) -> String {
        format!("<w:p><w:r><w:t xml:space=\"preserve\">{text}</w:t></w:r></w:p>")
    }

    #[test]
    fn converts_headings_paragraphs_and_inline_styles() {
        let styles = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>
  <w:style w:type="paragraph" w:styleId="Quote"><w:name w:val="Quote"/></w:style>
  <w:style w:type="character" w:styleId="CodeChar"><w:name w:val="Code"/></w:style>
</w:styles>"#;
        let body = r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>主标题</w:t></w:r></w:p>
            <w:p><w:r><w:t>第一段 </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>粗体</w:t></w:r><w:r><w:t> 与 </w:t></w:r><w:r><w:rPr><w:i/><w:strike/></w:rPr><w:t>斜体删除</w:t></w:r><w:r><w:t>。</w:t></w:r></w:p>
            <w:p><w:pPr><w:pStyle w:val="Quote"/></w:pPr><w:r><w:t>引用内容</w:t></w:r></w:p>
            <w:p><w:r><w:rPr><w:rStyle w:val="CodeChar"/></w:rPr><w:t>inline_fn()</w:t></w:r></w:p>"#
            .to_string();
        let docx = make_docx(&[
            ("word/document.xml", &wrap_body(&body)),
            ("word/styles.xml", styles),
        ]);
        let markdown = docx_to_markdown(&docx).expect("应解析成功");
        assert_eq!(
            markdown,
            "# 主标题\n\n第一段 **粗体** 与 *~~斜体删除~~*。\n\n> 引用内容\n\n`inline_fn()`\n"
        );
    }

    #[test]
    fn converts_lists_task_items_and_numbered_nesting() {
        let numbering = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:start w:val="1"/></w:lvl>
    <w:lvl w:ilvl="1"><w:numFmt w:val="decimal"/><w:start w:val="3"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#;
        let num_p = |text: &str, ilvl: usize| {
            format!(
                "<w:p><w:pPr><w:numPr><w:ilvl w:val=\"{ilvl}\"/><w:numId w:val=\"1\"/></w:numPr></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"
            )
        };
        let checkbox = |checked: &str| {
            format!(
                "<w:p><w:pPr><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"1\"/></w:numPr></w:pPr><w:r><w:sym w:font=\"Wingdings 2\" w:char=\"{checked}\"/></w:r><w:r><w:t>任务</w:t></w:r></w:p>"
            )
        };
        let body = format!(
            "{}{}{}{}{}",
            num_p("一", 0),
            num_p("子项 A", 1),
            num_p("子项 B", 1),
            num_p("二", 0),
            checkbox("F052")
        );
        let docx = make_docx(&[
            ("word/document.xml", &wrap_body(&body)),
            ("word/numbering.xml", numbering),
        ]);
        let markdown = docx_to_markdown(&docx).expect("应解析成功");
        assert!(markdown.contains("- 一\n"), "markdown: {markdown}");
        assert!(
            markdown.contains("  3. 子项 A\n  4. 子项 B"),
            "markdown: {markdown}"
        );
        assert!(markdown.contains("- 二\n"), "markdown: {markdown}");
        assert!(markdown.contains("- [x] 任务\n"), "markdown: {markdown}");
    }

    #[test]
    fn converts_tables_links_images_and_code_blocks() {
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/a" TargetMode="External"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/pic.png"/>
</Relationships>"#;
        let styles = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="CodeBlock"><w:name w:val="Code Block"/></w:style>
</w:styles>"#;
        let body = format!(
            r#"<w:p><w:hyperlink r:id="rId1"><w:r><w:t>链接</w:t></w:r></w:hyperlink><w:r><w:drawing><wp:docPr xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" descr="示意"/><a:blip xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" r:embed="rId2"/></w:drawing></w:r></w:p>
            <w:tbl>
              <w:tr>
                <w:tc>{p}</w:tc>
                <w:tc><w:tcPr><w:jc w:val="center"/></w:tcPr>{p}</w:tc>
              </w:tr>
              <w:tr>
                <w:tc>{p}</w:tc>
                <w:tc>{p}</w:tc>
              </w:tr>
            </w:tbl>
            <w:p><w:pPr><w:pStyle w:val="CodeBlock"/></w:pPr><w:r><w:t>fn main() {{</w:t><w:br/><w:t>  println!(&quot;hi&quot;);</w:t><w:br/><w:t>}}</w:t></w:r></w:p>"#,
            p = paragraph("A|B")
        );
        let docx = make_docx(&[
            ("word/document.xml", &wrap_body(&body)),
            ("word/styles.xml", styles),
            ("word/_rels/document.xml.rels", rels),
            ("word/media/pic.png", "PNG-BYTES"),
        ]);
        let markdown = docx_to_markdown(&docx).expect("应解析成功");
        assert!(
            markdown.contains("[链接](https://example.com/a)"),
            "markdown: {markdown}"
        );
        assert!(
            markdown.contains("![示意](data:image/png;base64,UE5HLUJZVEVT)"),
            "markdown: {markdown}"
        );
        assert!(
            markdown.contains("| A\\|B | A\\|B |\n| --- | :---: |\n| A\\|B | A\\|B |"),
            "markdown: {markdown}"
        );
        assert!(
            markdown.contains("fn main() {\n  println!(\"hi\");\n}"),
            "markdown: {markdown}"
        );
    }

    /// 用本应用导出的真实 DOCX 回归导入链路，覆盖上游 docx-rs 的样式与编号写法。
    #[cfg(feature = "export-docx")]
    #[test]
    fn roundtrips_docx_exported_by_app() {
        let source = "# 标题一\n\n正文 **粗体** 与 *斜体*。\n\n- 项目一\n- 项目二\n\n1. 第一\n2. 第二\n\n> 引用\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n";
        let bytes = crate::export::docx::render_docx_bytes(
            source,
            &crate::export::ExportOptions {
                title: "测试".into(),
                include_toc: false,
                base_dir: None,
            },
        )
        .expect("导出 DOCX 成功");
        let markdown = docx_to_markdown(&bytes).expect("导入 DOCX 成功");
        assert!(markdown.contains("# 标题一"), "markdown: {markdown}");
        assert!(
            markdown.contains("正文 **粗体** 与 *斜体*。"),
            "markdown: {markdown}"
        );
        assert!(
            markdown.contains("- 项目一\n- 项目二"),
            "markdown: {markdown}"
        );
        assert!(
            markdown.contains("1. 第一\n2. 第二"),
            "markdown: {markdown}"
        );
        assert!(markdown.contains("> 引用"), "markdown: {markdown}");
        assert!(
            markdown.contains("| **A** | **B** |\n| --- | --- |\n| 1 | 2 |"),
            "markdown: {markdown}"
        );
    }

    #[test]
    fn rejects_non_docx_and_empty_body() {
        assert_eq!(docx_to_markdown(b"not a zip"), None);
        let empty = make_docx(&[("word/document.xml", &wrap_body(""))]);
        assert_eq!(docx_to_markdown(&empty), None);
        let no_document = make_docx(&[("hello.txt", "world")]);
        assert_eq!(docx_to_markdown(&no_document), None);
    }
}
