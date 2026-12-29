//! HTML 导入转 Markdown：桌面与 Web 共用的纯 Rust 转换器。
//!
//! 不引入 HTML 解析依赖：内置容错分词与轻量树构建，覆盖标题、段落、列表（含嵌套与任务列表）、
//! 引用、代码块、行内样式、链接、图片、表格、分隔线与常见 HTML 实体；脚本、样式与文档头会被忽略。
//! 输出面向 CommonMark / GFM，可直接载入编辑器继续编辑。
//!
//! `docx` 子模块把 Word 文档先转成语义 HTML，再复用这里的转换管线。

pub(crate) mod docx;

/// 把 HTML 文本转换为 Markdown；无法提取内容时返回空字符串。
pub(crate) fn html_to_markdown(html: &str) -> String {
    let root = parse_html(html);
    let mut out = String::new();
    render_blocks(&root.children, &mut out);
    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

#[derive(Debug, Clone)]
enum Node {
    Text(String),
    Element(Element),
}

#[derive(Debug, Clone)]
struct Element {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

impl Element {
    fn new(tag: &str) -> Self {
        Self {
            tag: tag.to_string(),
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

enum Markup {
    Start {
        tag: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    End(String),
    Comment,
    Text(String),
}

const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

fn is_void_tag(tag: &str) -> bool {
    VOID_TAGS.contains(&tag)
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "li"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn parse_html(html: &str) -> Element {
    let mut stack = vec![Element::new("root")];
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    while pos < len {
        if bytes[pos] == b'<' {
            if let Some((markup, next)) = parse_markup(html, pos) {
                match markup {
                    Markup::Start {
                        tag,
                        attrs,
                        self_closing,
                    } => {
                        if matches!(
                            tag.as_str(),
                            "script" | "style" | "title" | "noscript" | "template"
                        ) {
                            pos = skip_raw_text(html, next, &tag);
                            continue;
                        }
                        close_implied(&mut stack, &tag);
                        let element = Element {
                            tag,
                            attrs,
                            children: Vec::new(),
                        };
                        if self_closing || is_void_tag(&element.tag) {
                            stack
                                .last_mut()
                                .expect("根节点始终存在")
                                .children
                                .push(Node::Element(element));
                        } else {
                            stack.push(element);
                        }
                        pos = next;
                        continue;
                    }
                    Markup::End(tag) => {
                        close_tag(&mut stack, &tag);
                        pos = next;
                        continue;
                    }
                    Markup::Comment => {
                        pos = next;
                        continue;
                    }
                    Markup::Text(text) => {
                        push_text(stack.last_mut().expect("根节点始终存在"), text);
                        pos = next;
                        continue;
                    }
                }
            }
            push_text(stack.last_mut().expect("根节点始终存在"), "<".to_string());
            pos += 1;
            continue;
        }
        let next = html[pos..].find('<').map_or(len, |offset| pos + offset);
        push_text(
            stack.last_mut().expect("根节点始终存在"),
            decode_entities(&html[pos..next]),
        );
        pos = next;
    }
    while stack.len() > 1 {
        let element = stack.pop().expect("栈长度大于 1");
        stack
            .last_mut()
            .expect("根节点始终存在")
            .children
            .push(Node::Element(element));
    }
    stack.pop().expect("根节点始终存在")
}

fn parse_markup(html: &str, pos: usize) -> Option<(Markup, usize)> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    if html[pos..].starts_with("<!--") {
        let end = html[pos + 4..]
            .find("-->")
            .map(|offset| pos + 4 + offset + 3)
            .unwrap_or(len);
        return Some((Markup::Comment, end));
    }
    if html[pos..].starts_with("<![CDATA[") {
        let start = pos + 9;
        let end = html[start..].find("]]>").map(|offset| start + offset);
        let text_end = end.unwrap_or(len);
        let next = end.map(|index| (index + 3).min(len)).unwrap_or(len);
        return Some((Markup::Text(html[start..text_end].to_string()), next));
    }
    if html[pos..].starts_with("<!") || html[pos..].starts_with("<?") {
        let end = html[pos..]
            .find('>')
            .map(|offset| pos + offset + 1)
            .unwrap_or(len);
        return Some((Markup::Comment, end));
    }
    if html[pos..].starts_with("</") {
        let mut index = pos + 2;
        while index < len && bytes[index].is_ascii_alphanumeric() {
            index += 1;
        }
        if index == pos + 2 {
            return None;
        }
        let tag = html[pos + 2..index].to_ascii_lowercase();
        let end = html[index..]
            .find('>')
            .map(|offset| index + offset + 1)
            .unwrap_or(len);
        return Some((Markup::End(tag), end));
    }
    let first = *bytes.get(pos + 1)?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut index = pos + 1;
    while index < len
        && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'-' | b':' | b'_'))
    {
        index += 1;
    }
    let tag = html[pos + 1..index].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let mut self_closing = false;
    loop {
        while index < len && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= len {
            return None;
        }
        if bytes[index] == b'>' {
            index += 1;
            break;
        }
        if bytes[index] == b'/' {
            if index + 1 < len && bytes[index + 1] == b'>' {
                self_closing = true;
                index += 2;
                break;
            }
            index += 1;
            continue;
        }
        let name_start = index;
        while index < len
            && !matches!(
                bytes[index],
                b'=' | b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r'
            )
        {
            index += 1;
        }
        let name = html[name_start..index].to_ascii_lowercase();
        while index < len && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let mut value = String::new();
        if index < len && bytes[index] == b'=' {
            index += 1;
            while index < len && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index < len && (bytes[index] == b'"' || bytes[index] == b'\'') {
                let quote = bytes[index];
                index += 1;
                let value_start = index;
                while index < len && bytes[index] != quote {
                    index += 1;
                }
                value = decode_entities(&html[value_start..index]);
                if index < len {
                    index += 1;
                }
            } else {
                let value_start = index;
                while index < len && !matches!(bytes[index], b'>' | b' ' | b'\t' | b'\n' | b'\r') {
                    index += 1;
                }
                value = decode_entities(&html[value_start..index]);
            }
        }
        if !name.is_empty() {
            attrs.push((name, value));
        }
    }
    Some((
        Markup::Start {
            tag,
            attrs,
            self_closing,
        },
        index,
    ))
}

fn skip_raw_text(html: &str, from: usize, tag: &str) -> usize {
    let lower = html[from..].to_ascii_lowercase();
    let needle = format!("</{tag}");
    match lower.find(&needle) {
        Some(offset) => {
            let close_start = from + offset;
            html[close_start..]
                .find('>')
                .map(|index| close_start + index + 1)
                .unwrap_or(html.len())
        }
        None => html.len(),
    }
}

fn push_text(parent: &mut Element, text: String) {
    if text.is_empty() {
        return;
    }
    if let Some(Node::Text(existing)) = parent.children.last_mut() {
        existing.push_str(&text);
    } else {
        parent.children.push(Node::Text(text));
    }
}

fn close_top(stack: &mut Vec<Element>, names: &[&str]) {
    while stack.len() > 1
        && stack
            .last()
            .is_some_and(|element| names.contains(&element.tag.as_str()))
    {
        let element = stack.pop().expect("栈长度大于 1");
        stack
            .last_mut()
            .expect("根节点始终存在")
            .children
            .push(Node::Element(element));
    }
}

fn close_implied(stack: &mut Vec<Element>, tag: &str) {
    if tag == "li" {
        close_top(stack, &["p", "li"]);
    } else if tag == "dt" || tag == "dd" {
        close_top(stack, &["p", "dt", "dd"]);
    } else if tag == "td" || tag == "th" {
        close_top(stack, &["p", "td", "th"]);
    } else if tag == "tr" {
        close_top(stack, &["p", "td", "th", "tr"]);
    } else if matches!(tag, "thead" | "tbody" | "tfoot") {
        close_top(stack, &["p", "td", "th", "tr", "thead", "tbody", "tfoot"]);
    } else if tag == "option" {
        close_top(stack, &["option"]);
    } else if is_block_tag(tag) {
        close_top(stack, &["p"]);
    }
}

fn close_tag(stack: &mut Vec<Element>, tag: &str) {
    let Some(index) = stack
        .iter()
        .rposition(|element| element.tag == tag && element.tag != "root")
    else {
        return;
    };
    while stack.len() > index {
        let element = stack.pop().expect("下标有效");
        stack
            .last_mut()
            .expect("根节点始终存在")
            .children
            .push(Node::Element(element));
    }
}

fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semicolon = after
            .char_indices()
            .take(12)
            .find(|(_, ch)| *ch == ';')
            .map(|(index, _)| index);
        if let Some(semi) = semicolon
            && let Some(decoded) = decode_entity(&after[..semi])
        {
            out.push_str(&decoded);
            rest = &after[semi + 1..];
            continue;
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(char::from_u32)
            .map(|ch| ch.to_string());
    }
    if let Some(decimal) = entity.strip_prefix('#') {
        return decimal
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|ch| ch.to_string());
    }
    let value = match entity.to_ascii_lowercase().as_str() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "laquo" => "«",
        "raquo" => "»",
        "ldquo" => "“",
        "rdquo" => "”",
        "lsquo" => "‘",
        "rsquo" => "’",
        "middot" => "·",
        "bull" => "•",
        "times" => "×",
        "divide" => "÷",
        "deg" => "°",
        "plusmn" => "±",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "sect" => "§",
        "para" => "¶",
        "micro" => "µ",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "zwsp" => "\u{200b}",
        "shy" => "\u{00ad}",
        _ => return None,
    };
    Some(value.to_string())
}

fn render_blocks(nodes: &[Node], out: &mut String) {
    let mut inline_run: Vec<&Node> = Vec::new();
    for node in nodes {
        match node {
            Node::Text(_) => inline_run.push(node),
            Node::Element(element) if is_block_tag(&element.tag) => {
                flush_inline(&mut inline_run, out);
                render_block_element(element, out);
            }
            Node::Element(_) => inline_run.push(node),
        }
    }
    flush_inline(&mut inline_run, out);
}

fn flush_inline(run: &mut Vec<&Node>, out: &mut String) {
    if run.is_empty() {
        return;
    }
    let rendered = render_inline(run.iter().copied());
    let cleaned = clean_paragraph(&rendered);
    if !cleaned.is_empty() {
        push_block(out, &cleaned);
    }
    run.clear();
}

fn render_blocks_to_string(nodes: &[Node]) -> String {
    let mut out = String::new();
    render_blocks(nodes, &mut out);
    out.trim().to_string()
}

fn push_block(out: &mut String, block: &str) {
    let block = block.trim_matches(['\n', '\r', ' ', '\t']);
    if block.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with("\n\n") {
        if out.ends_with('\n') {
            out.push('\n');
        } else {
            out.push_str("\n\n");
        }
    }
    out.push_str(block);
}

fn render_block_element(element: &Element, out: &mut String) {
    match element.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = element.tag[1..].parse::<usize>().unwrap_or(1).clamp(1, 6);
            let text = collapse_inline(&render_inline(&element.children));
            if !text.is_empty() {
                push_block(out, &format!("{} {}", "#".repeat(level), text));
            }
        }
        "p" => {
            let text = clean_paragraph(&render_inline(&element.children));
            if !text.is_empty() {
                push_block(out, &text);
            }
        }
        "blockquote" => {
            let inner = render_blocks_to_string(&element.children);
            if !inner.is_empty() {
                let quoted = inner
                    .lines()
                    .map(|line| {
                        if line.trim().is_empty() {
                            ">".to_string()
                        } else {
                            format!("> {line}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                push_block(out, &quoted);
            }
        }
        "pre" => {
            if let Some(code) = render_pre(element) {
                push_block(out, &code);
            }
        }
        "ul" => {
            let list = render_list(element, false);
            if !list.is_empty() {
                push_block(out, &list);
            }
        }
        "ol" => {
            let list = render_list(element, true);
            if !list.is_empty() {
                push_block(out, &list);
            }
        }
        "hr" => push_block(out, "---"),
        "table" => {
            if let Some(table) = render_table(element) {
                push_block(out, &table);
            }
        }
        "li" => {
            let content = render_blocks_to_string(&element.children);
            if !content.is_empty() {
                push_block(out, &format!("- {}", content));
            }
        }
        _ => render_blocks(&element.children, out),
    }
}

fn render_pre(element: &Element) -> Option<String> {
    let mut text = collect_text(element);
    text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.strip_prefix('\n').unwrap_or(&text);
    let content = text.trim_end_matches('\n');
    if content.trim().is_empty() {
        return None;
    }
    let language = language_from_class(element)
        .or_else(|| first_code_child(element).and_then(language_from_class))
        .map(|language| {
            language
                .chars()
                .filter(|ch| {
                    ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '_' | '#' | '.')
                })
                .collect::<String>()
        })
        .unwrap_or_default();
    let fence_len = (max_backtick_run(content) + 1).max(3);
    let fence = "`".repeat(fence_len);
    Some(format!("{fence}{language}\n{content}\n{fence}"))
}

fn first_code_child(element: &Element) -> Option<&Element> {
    element.children.iter().find_map(|child| match child {
        Node::Element(child_element) if child_element.tag == "code" => Some(child_element),
        Node::Element(child_element) => first_code_child(child_element),
        Node::Text(_) => None,
    })
}

fn language_from_class(element: &Element) -> Option<String> {
    let class = element.attr("class")?;
    for token in class.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if let Some(language) = lower
            .strip_prefix("language-")
            .or_else(|| lower.strip_prefix("lang-"))
            && !language.is_empty()
        {
            return Some(language.to_string());
        }
    }
    None
}

fn max_backtick_run(text: &str) -> usize {
    let mut max_run = 0usize;
    let mut current = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    max_run
}

fn render_list(element: &Element, ordered: bool) -> String {
    let start = element
        .attr("start")
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(1);
    let mut index = start;
    let mut items: Vec<String> = Vec::new();
    for child in &element.children {
        let Node::Element(child_element) = child else {
            continue;
        };
        match child_element.tag.as_str() {
            "li" => {
                let marker = if ordered {
                    format!("{index}. ")
                } else {
                    "- ".to_string()
                };
                index += 1;
                let task = match find_checkbox(child_element) {
                    Some(true) => "[x] ",
                    Some(false) => "[ ] ",
                    None => "",
                };
                let content = render_blocks_to_string(&child_element.children);
                let indent = " ".repeat(marker.len());
                let content = content.trim();
                let rendered = if content.is_empty() {
                    format!("{}{}", marker, task.trim_end())
                } else {
                    let mut lines = content.lines();
                    let first = lines.next().unwrap_or("");
                    let mut rendered = format!("{marker}{task}{first}");
                    for line in lines {
                        rendered.push('\n');
                        if !line.trim().is_empty() {
                            rendered.push_str(&indent);
                            rendered.push_str(line);
                        }
                    }
                    rendered
                };
                items.push(rendered);
            }
            "ul" | "ol" => {
                let nested = render_list(child_element, child_element.tag == "ol");
                if !nested.is_empty() {
                    let indented = nested
                        .lines()
                        .map(|line| {
                            if line.trim().is_empty() {
                                String::new()
                            } else {
                                format!("  {line}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    items.push(indented);
                }
            }
            _ => {}
        }
    }
    items.join("\n")
}

fn find_checkbox(element: &Element) -> Option<bool> {
    for child in &element.children {
        let Node::Element(child_element) = child else {
            continue;
        };
        if matches!(child_element.tag.as_str(), "ul" | "ol" | "table") {
            continue;
        }
        if child_element.tag == "input"
            && child_element
                .attr("type")
                .is_some_and(|value| value.eq_ignore_ascii_case("checkbox"))
        {
            let checked = child_element
                .attrs
                .iter()
                .any(|(key, value)| key == "checked" && !value.eq_ignore_ascii_case("false"));
            return Some(checked);
        }
        if let Some(found) = find_checkbox(child_element) {
            return Some(found);
        }
    }
    None
}

struct TableCell {
    text: String,
    align: Option<Alignment>,
}

#[derive(Clone, Copy)]
enum Alignment {
    Left,
    Center,
    Right,
}

fn render_table(element: &Element) -> Option<String> {
    let mut rows: Vec<Vec<TableCell>> = Vec::new();
    collect_rows(element, &mut rows);
    if rows.is_empty() {
        return None;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return None;
    }
    let mut out = String::new();
    out.push_str(&format_row(&rows[0], columns));
    out.push('\n');
    let mut separator = String::from("|");
    for column in 0..columns {
        let align = rows
            .iter()
            .find_map(|row| row.get(column).and_then(|cell| cell.align));
        separator.push(' ');
        separator.push_str(match align {
            Some(Alignment::Left) => ":---",
            Some(Alignment::Center) => ":---:",
            Some(Alignment::Right) => "---:",
            None => "---",
        });
        separator.push_str(" |");
    }
    out.push_str(&separator);
    for row in rows.iter().skip(1) {
        out.push('\n');
        out.push_str(&format_row(row, columns));
    }
    Some(out)
}

fn collect_rows(element: &Element, rows: &mut Vec<Vec<TableCell>>) {
    for child in &element.children {
        let Node::Element(child_element) = child else {
            continue;
        };
        match child_element.tag.as_str() {
            "tr" => {
                let mut cells = Vec::new();
                for cell in &child_element.children {
                    let Node::Element(cell_element) = cell else {
                        continue;
                    };
                    if cell_element.tag == "td" || cell_element.tag == "th" {
                        cells.push(TableCell {
                            text: table_cell_text(cell_element),
                            align: table_cell_align(cell_element),
                        });
                    }
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
            "thead" | "tbody" | "tfoot" => collect_rows(child_element, rows),
            _ => {}
        }
    }
}

fn table_cell_text(cell: &Element) -> String {
    let mut text = render_inline(&cell.children);
    text = text.replace("\\\n", "<br>");
    text = text.replace(['\n', '\r'], " ");
    let mut collapsed = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space && !collapsed.is_empty() {
                collapsed.push(' ');
            }
            pending_space = false;
            collapsed.push(ch);
        }
    }
    collapsed.trim().replace('|', "\\|")
}

fn table_cell_align(cell: &Element) -> Option<Alignment> {
    if let Some(align) = cell.attr("align") {
        match align.trim().to_ascii_lowercase().as_str() {
            "left" => return Some(Alignment::Left),
            "center" => return Some(Alignment::Center),
            "right" => return Some(Alignment::Right),
            _ => {}
        }
    }
    let style = cell.attr("style")?.to_ascii_lowercase();
    let compact = style.replace(' ', "");
    if compact.contains("text-align:center") {
        Some(Alignment::Center)
    } else if compact.contains("text-align:right") {
        Some(Alignment::Right)
    } else if compact.contains("text-align:left") {
        Some(Alignment::Left)
    } else {
        None
    }
}

fn format_row(cells: &[TableCell], columns: usize) -> String {
    let mut out = String::from("|");
    for column in 0..columns {
        let text = cells.get(column).map_or("", |cell| cell.text.as_str());
        out.push(' ');
        out.push_str(text);
        out.push_str(" |");
    }
    out
}

fn render_inline<'a>(nodes: impl IntoIterator<Item = &'a Node>) -> String {
    let mut out = String::new();
    for node in nodes {
        render_inline_node(node, &mut out);
    }
    out
}

fn render_inline_node(node: &Node, out: &mut String) {
    match node {
        Node::Text(text) => out.push_str(&escape_text(text)),
        Node::Element(element) => render_inline_element(element, out),
    }
}

fn render_inline_element(element: &Element, out: &mut String) {
    match element.tag.as_str() {
        "br" => out.push_str("\\\n"),
        "strong" | "b" => wrap_inline(element, "**", "**", out),
        "em" | "i" => wrap_inline(element, "*", "*", out),
        "del" | "s" | "strike" => wrap_inline(element, "~~", "~~", out),
        "code" => {
            let code = collect_text(element)
                .replace(['\n', '\r'], " ")
                .trim()
                .to_string();
            if !code.is_empty() {
                out.push_str(&inline_code(&code));
            }
        }
        "a" => {
            let text = render_inline(&element.children);
            let href = element.attr("href").map(str::trim).unwrap_or("");
            if href.is_empty() || is_unsafe_href(href) {
                out.push_str(&text);
            } else {
                let label = if text.trim().is_empty() {
                    escape_link_label(href)
                } else {
                    text.trim().to_string()
                };
                out.push_str(&format!("[{label}]({})", format_link_dest(href)));
            }
        }
        "img" => {
            let src = element.attr("src").map(str::trim).unwrap_or("");
            if !src.is_empty() && (is_safe_image_data_uri(src) || !is_unsafe_href(src)) {
                let alt =
                    collapse_inline(&element.attr("alt").unwrap_or("").replace(['[', ']'], ""));
                let dest = format_link_dest(src);
                let title = element
                    .attr("title")
                    .map(str::trim)
                    .filter(|title| !title.is_empty());
                if let Some(title) = title {
                    out.push_str(&format!(
                        "![{alt}]({dest} \"{}\")",
                        title.replace('"', "\\\"")
                    ));
                } else {
                    out.push_str(&format!("![{alt}]({dest})"));
                }
            }
        }
        "input" | "script" | "style" | "head" | "meta" | "link" | "title" => {}
        _ => {
            for child in &element.children {
                render_inline_node(child, out);
            }
        }
    }
}

fn wrap_inline(element: &Element, open: &str, close: &str, out: &mut String) {
    let inner = render_inline(&element.children);
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        if inner.chars().any(char::is_whitespace) {
            out.push(' ');
        }
        return;
    }
    let leading = inner.chars().next().is_some_and(char::is_whitespace);
    let trailing = inner.chars().last().is_some_and(char::is_whitespace);
    if leading {
        out.push(' ');
    }
    out.push_str(open);
    out.push_str(trimmed);
    out.push_str(close);
    if trailing {
        out.push(' ');
    }
}

fn inline_code(code: &str) -> String {
    let fence = "`".repeat(max_backtick_run(code) + 1);
    let needs_padding = code.starts_with('`')
        || code.ends_with('`')
        || code.starts_with(' ')
        || code.ends_with(' ');
    if needs_padding {
        format!("{fence} {code} {fence}")
    } else {
        format!("{fence}{code}{fence}")
    }
}

fn escape_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let leading = text.chars().next().is_some_and(char::is_whitespace);
    let trailing = text.chars().last().is_some_and(char::is_whitespace);
    let mut out = String::with_capacity(text.len() + 8);
    if leading {
        out.push(' ');
    }
    let mut previous_space = leading;
    let mut chars = text.chars().peekable();
    let mut previous: Option<char> = None;
    while let Some(ch) = chars.next() {
        if ch.is_whitespace() {
            if !previous_space {
                out.push(' ');
                previous_space = true;
            }
            previous = Some(ch);
            continue;
        }
        previous_space = false;
        // 单词内部的 `_`（两侧都是字母数字）在 CommonMark 中不能开启/闭合强调，
        // 不需要转义；只有位于词边界的 `_` 才可能被解析成斜体/粗体。
        let intraword_underscore = ch == '_'
            && previous.is_some_and(char::is_alphanumeric)
            && chars.peek().is_some_and(|next| next.is_alphanumeric());
        if !intraword_underscore && matches!(ch, '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '~') {
            out.push('\\');
        }
        out.push(ch);
        previous = Some(ch);
    }
    if trailing && !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

fn clean_paragraph(text: &str) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| escape_line_start(line.trim()))
        .collect();
    lines
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn escape_line_start(line: &str) -> String {
    if line.starts_with('#') || line.starts_with('>') {
        return format!("\\{line}");
    }
    if line.starts_with("- ") || line.starts_with("+ ") || line.starts_with("---") {
        return format!("\\{line}");
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && line[digits..].starts_with(". ") {
        return format!("\\{line}");
    }
    line.to_string()
}

fn collapse_inline(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn is_unsafe_href(href: &str) -> bool {
    let lower = href.trim_start().to_ascii_lowercase();
    lower.starts_with("javascript:") || lower.starts_with("vbscript:") || lower.starts_with("data:")
}

/// `<img>` 上下文允许内嵌图片 data URI（与 HTML 清洗口径一致），链接仍禁用 data:。
fn is_safe_image_data_uri(src: &str) -> bool {
    let Some(rest) = src.strip_prefix("data:image/") else {
        return false;
    };
    let Some((mime, payload)) = rest.split_once(";base64,") else {
        return false;
    };
    matches!(
        mime.to_ascii_lowercase().as_str(),
        "png"
            | "jpeg"
            | "jpg"
            | "gif"
            | "webp"
            | "bmp"
            | "tiff"
            | "svg+xml"
            | "x-icon"
            | "vnd.microsoft.icon"
    ) && !payload.is_empty()
        && payload
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
}

fn format_link_dest(url: &str) -> String {
    if url
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | '<' | '>'))
    {
        format!(
            "<{}>",
            url.replace('<', "%3C")
                .replace('>', "%3E")
                .replace(' ', "%20")
        )
    } else {
        url.to_string()
    }
}

fn escape_link_label(label: &str) -> String {
    label
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn collect_text(element: &Element) -> String {
    let mut out = String::new();
    collect_text_into(element, &mut out);
    out
}

fn collect_text_into(element: &Element, out: &mut String) {
    for child in &element.children {
        match child {
            Node::Text(text) => out.push_str(text),
            Node::Element(child_element) => {
                if child_element.tag == "br" {
                    out.push('\n');
                } else if !matches!(child_element.tag.as_str(), "script" | "style") {
                    collect_text_into(child_element, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::html_to_markdown;

    #[test]
    fn converts_headings_paragraphs_and_inline_styles() {
        let html = r#"<!DOCTYPE html><html><head><title>页面标题</title><style>p { color: red; }</style></head><body><h1>主标题</h1><p>第一段 <strong>粗体</strong> 与 <em>斜体</em>。</p><p>第二行<br>换行</p></body></html>"#;
        assert_eq!(
            html_to_markdown(html),
            "# 主标题\n\n第一段 **粗体** 与 *斜体*。\n\n第二行\\\n换行\n"
        );
    }

    #[test]
    fn converts_links_images_entities_and_inline_code() {
        let html = r#"<p>看 <a href="https://example.com/a b">链接</a> 与 <img src="a.png" alt="图片" title="说明"> &amp; &lt;tag&gt; <code>a`b</code></p>"#;
        let markdown = html_to_markdown(html);
        assert!(markdown.contains("[链接](<https://example.com/a%20b>)"));
        assert!(markdown.contains("![图片](a.png \"说明\")"));
        assert!(markdown.contains("& \\<tag>"));
        assert!(markdown.contains("``a`b``"));
    }

    #[test]
    fn converts_nested_and_task_lists() {
        let html = r#"<ul><li>一</li><li>二<ul><li>子项</li></ul></li></ul><ol start="3"><li>三</li><li>四</li></ol><ul><li><input type="checkbox" checked>完成</li><li><input type="checkbox">待办</li></ul>"#;
        assert_eq!(
            html_to_markdown(html),
            "- 一\n- 二\n\n  - 子项\n\n3. 三\n4. 四\n\n- [x] 完成\n- [ ] 待办\n"
        );
    }

    #[test]
    fn converts_code_blocks_with_language() {
        let html = "<pre><code class=\"language-rust\">fn main() {\n    println!(\"hi\");\n}\n</code></pre>";
        assert_eq!(
            html_to_markdown(html),
            "```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n"
        );
        let with_fence = "<pre>```\ninner\n```</pre>";
        assert_eq!(
            html_to_markdown(with_fence),
            "````\n```\ninner\n```\n````\n"
        );
    }

    #[test]
    fn converts_blockquotes_and_rules() {
        let html = "<blockquote><p>引用一</p><p>引用二</p></blockquote><hr>";
        assert_eq!(html_to_markdown(html), "> 引用一\n>\n> 引用二\n\n---\n");
    }

    #[test]
    fn converts_tables_with_alignment_and_pipe_escaping() {
        let html = r#"<table><thead><tr><th>名称</th><th align="center">数量</th></tr></thead><tbody><tr><td>A|B</td><td>2</td></tr><tr><td>C</td><td style="text-align: right">3</td></tr></tbody></table>"#;
        assert_eq!(
            html_to_markdown(html),
            "| 名称 | 数量 |\n| --- | :---: |\n| A\\|B | 2 |\n| C | 3 |\n"
        );
    }

    #[test]
    fn strips_scripts_comments_and_tolerates_malformed_markup() {
        let html = "<div><!-- 注释 --><p>正文<script>alert(1)</script><p>下一段</div>";
        assert_eq!(html_to_markdown(html), "正文\n\n下一段\n");
        assert_eq!(html_to_markdown("   "), "");
        assert_eq!(html_to_markdown("纯文本"), "纯文本\n");
    }

    #[test]
    fn escapes_markdown_syntax_in_plain_text() {
        let html =
            "<p># 不是标题</p><p>- 不是列表</p><p>1. 不是列表</p><p>a*b_c[d]</p><p>_word_</p>";
        assert_eq!(
            html_to_markdown(html),
            "\\# 不是标题\n\n\\- 不是列表\n\n\\1. 不是列表\n\na\\*b_c\\[d\\]\n\n\\_word\\_\n"
        );
    }

    #[test]
    fn drops_unsafe_links_and_keeps_plain_text() {
        let html = r#"<p><a href="javascript:alert(1)">点我</a> <img src="javascript:void(0)" alt="坏图"></p>"#;
        assert_eq!(html_to_markdown(html), "点我\n");
    }

    #[test]
    fn keeps_safe_image_data_uris_and_drops_other_data_uris() {
        let html = r#"<p><img src="data:image/png;base64,AAAA" alt="内嵌"> <img src="data:application/javascript;base64,AAAA" alt="坏图"> <a href="data:image/png;base64,AAAA">坏链</a></p>"#;
        assert_eq!(
            html_to_markdown(html),
            "![内嵌](data:image/png;base64,AAAA)  坏链\n"
        );
    }
}
