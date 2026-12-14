//! 浏览器 DOM 小工具。
//!
//! Web 编辑器直接用原生 DOM 承载所见即所得内容，这些函数集中处理元素创建、
//! 光标位置换算和节点遍历，避免 `main.rs` 被底层 API 淹没。

use wasm_bindgen::JsCast;
use web_sys::{Document, Element, EventTarget, HtmlElement, Node, Range};

/// 空块光标占位符（零宽空格 U+200B）。
///
/// flex 列表块里的空文本节点不产生行盒，光标会被算到圆点/勾选框之前；
/// 放入一个零宽空格即可得到正常行盒。占位符在读写文本时统一剔除，不会进入 Markdown。
pub const CARET_PAD: char = '\u{200b}';

/// 剔除文本里的光标占位符，保证读写往返不污染文档内容。
pub fn strip_caret_pad(value: &str) -> String {
    value.chars().filter(|c| *c != CARET_PAD).collect()
}

/// 取当前页面文档；浏览器环境下必然存在。
pub fn document() -> Document {
    web_sys::window()
        .expect("浏览器窗口应存在")
        .document()
        .expect("页面文档应存在")
}

/// 创建带类名的 HTML 元素。
pub fn element(doc: &Document, tag: &str, class: &str) -> HtmlElement {
    let el = doc.create_element(tag).expect("创建元素失败");
    let el: HtmlElement = el.dyn_into().expect("元素应为 HtmlElement");
    if !class.is_empty() {
        el.set_class_name(class);
    }
    el
}

/// 创建文本节点。
pub fn text(doc: &Document, value: &str) -> Node {
    doc.create_text_node(value).into()
}

/// 追加子节点。
pub fn append(parent: &Node, child: &Node) {
    let _ = parent.append_child(child);
}

/// 清空元素内容。
pub fn clear(el: &Element) {
    while let Some(first) = el.first_child() {
        let _ = el.remove_child(&first);
    }
}

/// 设置属性（空值等价于移除）。
pub fn set_attr(el: &Element, name: &str, value: &str) {
    if value.is_empty() {
        let _ = el.remove_attribute(name);
    } else {
        let _ = el.set_attribute(name, value);
    }
}

/// 读取属性，缺失时返回空串。
pub fn attr(el: &Element, name: &str) -> String {
    el.get_attribute(name).unwrap_or_default()
}

/// 把节点规整为元素；文本节点取其父元素。
pub fn as_element(node: &Node) -> Option<Element> {
    node.dyn_ref::<Element>()
        .cloned()
        .or_else(|| node.parent_element())
}

/// 从事件目标向上找最近的元素。
pub fn event_element(target: &EventTarget) -> Option<Element> {
    target.dyn_ref::<Element>().cloned().or_else(|| {
        target
            .dyn_ref::<Node>()
            .and_then(|node| node.parent_element())
    })
}

/// 从节点向上找到所属编辑块。
pub fn closest_block(node: &Node) -> Option<HtmlElement> {
    let el = as_element(node)?;
    el.closest("[data-block]")
        .ok()
        .flatten()?
        .dyn_into::<HtmlElement>()
        .ok()
}

/// 当前选区范围。
pub fn selected_range(doc: &Document) -> Option<Range> {
    let selection = doc.default_view()?.get_selection().ok()??;
    if selection.range_count() == 0 {
        return None;
    }
    selection.get_range_at(0).ok()
}

/// 光标在元素内按 UTF-16 单元计数的偏移；选区不在元素内时返回 `None`。
pub fn caret_offset(root: &Element) -> Option<usize> {
    let range = selected_range(&root.owner_document()?)?;
    let container = range.start_container().ok()?;
    let offset = range.start_offset().ok()?;
    if !root.contains(Some(&container)) {
        return None;
    }
    let doc = root.owner_document()?;
    let prefix = doc.create_range().ok()?;
    let _ = prefix.set_start_before(root);
    let _ = prefix.set_end(&container, offset);
    let value = prefix.to_string().as_string().unwrap_or_default();
    Some(strip_caret_pad(&value).encode_utf16().count())
}

/// 把光标放到元素内指定 UTF-16 偏移处。
pub fn set_caret(root: &Element, offset: usize) {
    let Some(doc) = root.owner_document() else {
        return;
    };
    let Ok(range) = doc.create_range() else {
        return;
    };
    let nodes = text_nodes(root);
    if nodes.is_empty() {
        // 空块若带行首装饰（列表圆点 / 任务勾选框），把光标放到装饰之后，
        // 否则 set_start(root, 0) 会让光标显示在圆点前面。
        let skip = root
            .first_child()
            .filter(|first| {
                first
                    .dyn_ref::<Element>()
                    .is_some_and(|el| el.class_list().contains("md-check"))
            })
            .map(|_| 1)
            .unwrap_or(0);
        let _ = range.set_start(root, skip);
        range.collapse();
    } else {
        let mut remaining = offset;
        let mut placed = false;
        for node in &nodes {
            let len = node
                .text_content()
                .unwrap_or_default()
                .encode_utf16()
                .count();
            if remaining <= len {
                let _ = range.set_start(node, remaining as u32);
                range.collapse();
                placed = true;
                break;
            }
            remaining -= len;
        }
        if !placed {
            let last = nodes.last().expect("非空节点列表");
            let len = last
                .text_content()
                .unwrap_or_default()
                .encode_utf16()
                .count();
            let _ = range.set_start(last, len as u32);
            range.collapse();
        }
    }
    if let Some(selection) = doc
        .default_view()
        .and_then(|window| window.get_selection().ok())
        .flatten()
    {
        let _ = selection.remove_all_ranges();
        let _ = selection.add_range(&range);
    }
}

/// 把元素内按 UTF-16 偏移给定的区间构造成 DOM Range。
/// 偏移跨越多个文本节点时也能正确设置起止点，查找定位与替换共用。
pub fn range_for(root: &Element, start: u32, end: u32) -> Option<Range> {
    let doc = root.owner_document()?;
    let range = doc.create_range().ok()?;
    let nodes = text_nodes(root);
    let locate = |offset: u32, at_end: bool| -> Option<(Node, u32)> {
        if nodes.is_empty() {
            return Some((root.clone().into(), 0));
        }
        let mut remaining = offset;
        for node in &nodes {
            let len = node
                .text_content()
                .unwrap_or_default()
                .encode_utf16()
                .count() as u32;
            if remaining < len || (at_end && remaining == len) {
                return Some((node.clone(), remaining));
            }
            remaining -= len;
        }
        let last = nodes.last().expect("非空节点列表");
        let len = last
            .text_content()
            .unwrap_or_default()
            .encode_utf16()
            .count() as u32;
        Some((last.clone(), len))
    };
    let (start_node, start_off) = locate(start, false)?;
    let (end_node, end_off) = locate(end, true)?;
    range.set_start(&start_node, start_off).ok()?;
    range.set_end(&end_node, end_off).ok()?;
    Some(range)
}

/// 把元素内按 UTF-16 偏移给定的区间选中并滚动到可见处，供查找命中定位使用。
pub fn select_range(root: &Element, start: u32, end: u32) -> bool {
    let Some(doc) = root.owner_document() else {
        return false;
    };
    let Some(range) = range_for(root, start, end) else {
        return false;
    };
    let Some(start_node) = range.start_container().ok() else {
        return false;
    };
    let Some(selection) = doc
        .default_view()
        .and_then(|window| window.get_selection().ok())
        .flatten()
    else {
        return false;
    };
    let _ = selection.remove_all_ranges();
    if selection.add_range(&range).is_err() {
        return false;
    }
    // 命中可能位于滚动区域外，把起点元素滚进视野。
    if let Some(el) = as_element(&start_node) {
        el.scroll_into_view();
    }
    true
}

/// 用给定文本替换 Range 当前选中的内容（不依赖已废弃的 execCommand）。
pub fn replace_range(range: &Range, insert: &str, doc: &Document) -> bool {
    let node = doc.create_text_node(insert);
    if range.delete_contents().is_err() || range.insert_node(&node).is_err() {
        return false;
    }
    range.set_start_after(&node).ok();
    range.collapse();
    true
}

/// 递归收集元素内的文本节点（按文档顺序）。
pub fn text_nodes(root: &Node) -> Vec<Node> {
    let mut result = Vec::new();
    collect_text_nodes(root, &mut result);
    result
}

fn collect_text_nodes(node: &Node, out: &mut Vec<Node>) {
    if node.node_type() == Node::TEXT_NODE {
        out.push(node.clone());
        return;
    }
    let mut child = node.first_child();
    while let Some(current) = child {
        collect_text_nodes(&current, out);
        child = current.next_sibling();
    }
}

/// 光标所在的表格上下文：单元格、所在行与列索引（均从 0 计）。
///
/// 从 Range 起点向上找最近的 `td`/`th`，再数出它在其行、其列中的序号。
/// 用于表格右键的增删行列操作定位当前单元格。
pub struct TableCellContext {
    /// 当前单元格所在的行元素（`tr`）。
    pub row: Element,
    /// 当前行所在的 `tbody`。
    pub body: Element,
    /// 单元格在行内的列索引。
    pub column: usize,
    /// 行在 tbody 内的行索引（含表头行，表头通常是第 0 行）。
    pub row_index: usize,
}

/// 取元素的所有子元素（web-sys 的 `HtmlCollection` 无迭代器，统一转成 Vec 便于遍历）。
pub fn element_children(el: &Element) -> Vec<Element> {
    let list = el.children();
    (0..list.length())
        .filter_map(|index| list.item(index))
        .collect()
}

/// 从给定 Range 起点定位光标所在的表格单元格；不在表格内返回 `None`。
pub fn table_cell_context(range: &Range) -> Option<TableCellContext> {
    let container = range.start_container().ok()?;
    let start = as_element(&container)?;
    let cell = start.closest("td, th").ok().flatten()?;
    let row = cell.closest("tr").ok().flatten()?;
    let body = row.closest("tbody").ok().flatten()?;

    // 列索引：统计同一行内、当前单元格之前的单元格数。
    let mut column = 0usize;
    let mut sibling = cell.previous_sibling();
    while let Some(node) = sibling {
        if node
            .dyn_ref::<Element>()
            .is_some_and(|el| matches!(el.tag_name().as_str(), "TD" | "TH"))
        {
            column += 1;
        }
        sibling = node.previous_sibling();
    }

    // 行索引：统计 tbody 内、当前行之前的行数。
    let mut row_index = 0usize;
    let mut prev = row.previous_sibling();
    while let Some(node) = prev {
        if node
            .dyn_ref::<Element>()
            .is_some_and(|el| el.tag_name() == "TR")
        {
            row_index += 1;
        }
        prev = node.previous_sibling();
    }

    Some(TableCellContext {
        row,
        body,
        column,
        row_index,
    })
}
