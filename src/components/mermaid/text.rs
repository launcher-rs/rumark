//! TUI Text 模式下的 Mermaid 纯文本字符画渲染。
//!
//! 复用 `mermaid-renderer` 的严格解析器拿到 `Graph`（节点、边、方向、子图），
//! 再按终端字符格重新分层布局并绘制 Unicode 框线，保证中文标签不被像素缩放挤压。
//! 仅依赖解析结果，不复制参考项目的解析/布局代码（SySL-1.0）。

use std::collections::{HashMap, HashSet, VecDeque};

use mermaid_renderer::ir::{
    DiagramKind, Direction, GitGraphCommitType, GitGraphData, Graph, NodeShape, PieSlice,
    QuadrantData, TimelineData, XYChartData, XYSeriesKind,
};

/// 字符画片段的着色类别，由调用方映射到当前主题。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AsciiTone {
    /// 节点框线（加粗高对比）。
    BoxBorder,
    /// 节点框内标签。
    Box,
    /// 连线与箭头（加粗高对比）。
    Edge,
    /// 连线标签（强调色）。
    Label,
    /// 次级文字。
    Muted,
}

/// 一行字符画中的一个样式片段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AsciiSpan {
    pub(crate) text: String,
    pub(crate) tone: AsciiTone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cell {
    ch: char,
    tone: AsciiTone,
    /// 节点框/文字已占用，连线不得覆盖。
    solid: bool,
    /// 全角字符的第二列占位：输出时跳过，避免中文字符间多出空格。
    continuation: bool,
    /// 连线格（边标签可覆盖，节点不可覆盖）。
    is_edge: bool,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            tone: AsciiTone::Muted,
            solid: false,
            continuation: false,
            is_edge: false,
        }
    }
}

/// 一条边的折线路径与可选标签。
struct EdgePath {
    waypoints: Vec<(usize, usize)>,
    label: Option<String>,
    vertical: bool,
    source_id: String,
    target_cx: usize,
    /// 同分叉点多标签边的左右偏好（按目标列有序分配）。
    prefer_left: bool,
}

#[derive(Clone, Debug)]
struct PlacedNode {
    id: String,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    lines: Vec<String>,
    shape: NodeShape,
}

impl PlacedNode {
    fn cx(&self) -> usize {
        self.x + self.w / 2
    }

    fn bottom(&self) -> usize {
        self.y + self.h - 1
    }

    fn mid_y(&self) -> usize {
        self.y + self.h / 2
    }
}

#[derive(Clone, Copy, Debug)]
struct BoxChars {
    tl: char,
    tr: char,
    bl: char,
    br: char,
}

const H: char = '─';
const V: char = '│';
const ARROW_DOWN: char = '▼';
const ARROW_RIGHT: char = '▶';

/// 字符显示宽度：CJK / 全角按 2 列，其余按 1 列。
fn char_width(ch: char) -> usize {
    let cp = ch as u32;
    if (0x1100..=0x115f).contains(&cp)
        || (0x2e80..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f300..=0x1faff).contains(&cp)
    {
        2
    } else {
        1
    }
}

fn text_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// 按显示宽度折行，避免中文标签超出节点框。
fn wrap_label(label: &str, max_width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw in label.lines() {
        let mut current = String::new();
        let mut width = 0;
        for ch in raw.chars() {
            let cw = char_width(ch);
            if width + cw > max_width && !current.is_empty() {
                out.push(std::mem::take(&mut current));
                width = 0;
            }
            current.push(ch);
            width += cw;
        }
        out.push(current);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// 节点显示文本：无标签的虚拟起止/分叉节点补符号，避免出现看不出含义的空框。
fn node_display_lines(node: &mermaid_renderer::ir::Node, max_width: usize) -> Vec<String> {
    let label = node.label.trim();
    if !label.is_empty() {
        return wrap_label(label, max_width);
    }
    match node.shape {
        NodeShape::Circle => vec!["●".to_string()],
        NodeShape::DoubleCircle => vec!["◎".to_string()],
        NodeShape::ForkJoin => vec!["◆".to_string()],
        _ => wrap_label(&node.id, max_width),
    }
}

fn box_chars(shape: NodeShape) -> BoxChars {
    match shape {
        NodeShape::Rectangle
        | NodeShape::Subroutine
        | NodeShape::Cylinder
        | NodeShape::ForkJoin => BoxChars {
            tl: '┌',
            tr: '┐',
            bl: '└',
            br: '┘',
        },
        // 圆角、菱形、stadium、圆形等统一用圆角框，视觉上和参考项目一致。
        _ => BoxChars {
            tl: '╭',
            tr: '╮',
            bl: '╰',
            br: '╯',
        },
    }
}

/// 把 Mermaid 围栏正文渲染成 TUI 纯文本字符画；不支持的图表返回 `None`。
#[cfg(feature = "mermaid-render")]
pub(crate) fn render_mermaid_ascii(source: &str, max_cols: usize) -> Option<Vec<Vec<AsciiSpan>>> {
    let parsed = mermaid_renderer::parse_mermaid_strict(source).ok()?;
    render_graph_ascii(&parsed.graph, max_cols)
}

/// 按图型选择字符画渲染器。部分图型（如象限图）也会填充 `nodes`，
/// 必须先按 `kind` 分流，否则会被当成普通流程图画成竖排方框。
pub(crate) fn render_graph_ascii(graph: &Graph, max_cols: usize) -> Option<Vec<Vec<AsciiSpan>>> {
    match graph.kind {
        DiagramKind::Timeline => render_timeline_ascii(&graph.timeline, max_cols),
        DiagramKind::GitGraph => render_gitgraph_ascii(&graph.gitgraph, max_cols),
        DiagramKind::XYChart => render_xychart_ascii(&graph.xychart, max_cols),
        DiagramKind::Quadrant => render_quadrant_ascii(&graph.quadrant, max_cols),
        DiagramKind::Pie => render_pie_ascii(
            &graph.pie_slices,
            graph.pie_title.as_deref(),
            graph.pie_show_data,
            max_cols,
        ),
        _ => render_flowchart_ascii(graph, max_cols),
    }
}

/// 把通用节点/边图（流程图、状态图、类图等）栅格化为 Unicode 框线字符画。
fn render_flowchart_ascii(graph: &Graph, max_cols: usize) -> Option<Vec<Vec<AsciiSpan>>> {
    let max_cols = max_cols.clamp(24, 160);
    let visible: Vec<&mermaid_renderer::ir::Node> = graph.nodes.values().collect();
    if visible.is_empty() || visible.len() > 40 || graph.edges.len() > 80 {
        return None;
    }

    let vertical = !matches!(graph.direction, Direction::LeftRight | Direction::RightLeft);
    let levels = assign_levels(graph);
    let nodes = place_nodes(&visible, graph, &levels, vertical, max_cols)?;
    let (width, height) = grid_size(&nodes);
    let mut grid = vec![vec![Cell::default(); width]; height];

    draw_nodes(&mut grid, &nodes);
    draw_edges(&mut grid, graph, &nodes, vertical);

    // 每层节点在 place_nodes 中已按 max_cols 居中，这里直接输出避免二次偏移。
    let mut lines = Vec::with_capacity(height);
    for row in grid {
        let mut spans: Vec<AsciiSpan> = Vec::new();
        for cell in row {
            push_cell_span(&mut spans, cell);
        }
        lines.push(spans);
    }
    Some(lines)
}

/// 按边关系分层；环路中的剩余节点按源码顺序放到末层。
fn assign_levels(graph: &Graph) -> HashMap<String, usize> {
    let mut ids: Vec<String> = graph.nodes.keys().cloned().collect();
    ids.sort_by_key(|id| graph.node_order.get(id).copied().unwrap_or(usize::MAX));
    let mut indegree: HashMap<String, usize> = HashMap::new();
    let mut outgoing: HashMap<String, Vec<String>> = HashMap::new();
    for id in &ids {
        indegree.insert(id.clone(), 0);
        outgoing.insert(id.clone(), Vec::new());
    }
    for edge in &graph.edges {
        if let (Some(to), Some(from_degree)) =
            (outgoing.get_mut(&edge.from), indegree.get_mut(&edge.to))
        {
            if to.contains(&edge.to) {
                continue;
            }
            to.push(edge.to.clone());
            *from_degree += 1;
        }
    }
    let mut level: HashMap<String, usize> = HashMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for id in &ids {
        if indegree.get(id).copied().unwrap_or(0) == 0 {
            level.insert(id.clone(), 0);
            queue.push_back(id.clone());
        }
    }
    while let Some(id) = queue.pop_front() {
        let cur = level.get(&id).copied().unwrap_or(0);
        if let Some(next) = outgoing.get(&id) {
            for to in next {
                let e = level.entry(to.clone()).or_insert(0);
                *e = (*e).max(cur + 1);
                if let Some(deg) = indegree.get_mut(to) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        queue.push_back(to.clone());
                    }
                }
            }
        }
    }
    let orphan = level.values().copied().max().map_or(0, |max| max + 1);
    for id in &ids {
        level.entry(id.clone()).or_insert(orphan);
    }
    level
}

fn place_nodes(
    visible: &[&mermaid_renderer::ir::Node],
    graph: &Graph,
    levels: &HashMap<String, usize>,
    vertical: bool,
    max_cols: usize,
) -> Option<Vec<PlacedNode>> {
    let max_level = levels.values().copied().max().unwrap_or(0);
    let mut buckets: Vec<Vec<&mermaid_renderer::ir::Node>> = vec![Vec::new(); max_level + 1];
    for node in visible {
        let lv = levels.get(&node.id).copied().unwrap_or(max_level);
        buckets[lv].push(node);
    }
    for bucket in &mut buckets {
        bucket.sort_by_key(|n| graph.node_order.get(&n.id).copied().unwrap_or(usize::MAX));
    }

    let h_gap = if vertical { 3 } else { 6 };
    let v_gap = if vertical { 3 } else { 2 };
    let mut placed = Vec::new();

    if vertical {
        let mut y = 0usize;
        for bucket in &buckets {
            if bucket.is_empty() {
                continue;
            }
            let dims: Vec<(Vec<String>, usize, usize)> = bucket
                .iter()
                .map(|n| {
                    let lines = node_display_lines(n, 16);
                    let text_w = lines.iter().map(|l| text_width(l)).max().unwrap_or(0);
                    let w = (text_w + 4).clamp(7, max_cols);
                    let h = (lines.len() + 2).max(3);
                    (lines, w, h)
                })
                .collect();
            let row_w: usize =
                dims.iter().map(|(_, w, _)| *w).sum::<usize>() + h_gap * (dims.len() - 1);
            let row_h = dims.iter().map(|(_, _, h)| *h).max().unwrap_or(3);
            let gap = if row_w > max_cols {
                let total_nodes: usize = dims.iter().map(|(_, w, _)| *w).sum();
                let remain = max_cols.saturating_sub(total_nodes);
                if remain <= dims.len() {
                    1
                } else {
                    (remain / (dims.len() - 1)).max(1)
                }
            } else {
                h_gap
            };
            let mut x = max_cols.saturating_sub(row_w) / 2;
            for (node, (lines, w, h)) in bucket.iter().zip(dims.iter()) {
                placed.push(PlacedNode {
                    id: node.id.clone(),
                    x,
                    y: y + (row_h - h) / 2,
                    w: *w,
                    h: *h,
                    lines: lines.clone(),
                    shape: node.shape,
                });
                x += w + gap;
            }
            y += row_h + v_gap;
        }
    } else {
        // 横向图自动收紧标签折行宽度与列间距，尽量在终端宽度内完整显示。
        let non_empty: Vec<&Vec<&mermaid_renderer::ir::Node>> =
            buckets.iter().filter(|b| !b.is_empty()).collect();
        let (mut wrap, mut col_gap) = (16, h_gap);
        for (wrap_try, gap_try) in [(16, h_gap), (12, 3), (8, 2)] {
            let total: usize = non_empty
                .iter()
                .map(|bucket| {
                    bucket
                        .iter()
                        .map(|n| {
                            let lines = node_display_lines(n, wrap_try);
                            lines
                                .iter()
                                .map(|l| text_width(l))
                                .max()
                                .unwrap_or(0)
                                .saturating_add(4)
                                .clamp(7, max_cols)
                        })
                        .max()
                        .unwrap_or(7)
                })
                .sum::<usize>()
                + gap_try * non_empty.len().saturating_sub(1);
            wrap = wrap_try;
            col_gap = gap_try;
            if total <= max_cols {
                break;
            }
        }
        let mut x = 0usize;
        for bucket in &buckets {
            if bucket.is_empty() {
                continue;
            }
            let dims: Vec<(Vec<String>, usize, usize)> = bucket
                .iter()
                .map(|n| {
                    let lines = node_display_lines(n, wrap);
                    let text_w = lines.iter().map(|l| text_width(l)).max().unwrap_or(0);
                    let w = (text_w + 4).clamp(7, max_cols);
                    let h = (lines.len() + 2).max(3);
                    (lines, w, h)
                })
                .collect();
            let col_w = dims.iter().map(|(_, w, _)| *w).max().unwrap_or(7);
            let mut y = 0usize;
            for (node, (lines, w, h)) in bucket.iter().zip(dims.iter()) {
                placed.push(PlacedNode {
                    id: node.id.clone(),
                    x: x + (col_w - w) / 2,
                    y,
                    w: *w,
                    h: *h,
                    lines: lines.clone(),
                    shape: node.shape,
                });
                y += h + v_gap;
            }
            x += col_w + col_gap;
        }
    }
    Some(placed)
}

fn grid_size(nodes: &[PlacedNode]) -> (usize, usize) {
    let w = nodes.iter().map(|n| n.x + n.w).max().unwrap_or(0);
    let h = nodes.iter().map(|n| n.y + n.h).max().unwrap_or(0);
    (w, h)
}

fn set_cell(grid: &mut [Vec<Cell>], x: usize, y: usize, cell: Cell) {
    if let Some(slot) = grid.get_mut(y).and_then(|row| row.get_mut(x)) {
        *slot = cell;
    }
}

fn draw_nodes(grid: &mut [Vec<Cell>], nodes: &[PlacedNode]) {
    for node in nodes {
        let bc = box_chars(node.shape);
        let border = Cell {
            ch: ' ',
            tone: AsciiTone::BoxBorder,
            solid: true,
            continuation: false,
            is_edge: false,
        };
        let mut top = border;
        top.ch = bc.tl;
        set_cell(grid, node.x, node.y, top);
        let mut tr = border;
        tr.ch = bc.tr;
        set_cell(grid, node.x + node.w - 1, node.y, tr);
        let mut bl = border;
        bl.ch = bc.bl;
        set_cell(grid, node.x, node.bottom(), bl);
        let mut br = border;
        br.ch = bc.br;
        set_cell(grid, node.x + node.w - 1, node.bottom(), br);
        for x in (node.x + 1)..(node.x + node.w - 1) {
            let mut hcell = border;
            hcell.ch = H;
            set_cell(grid, x, node.y, hcell);
            set_cell(grid, x, node.bottom(), hcell);
        }
        for y in (node.y + 1)..node.bottom() {
            let mut vcell = border;
            vcell.ch = V;
            set_cell(grid, node.x, y, vcell);
            set_cell(grid, node.x + node.w - 1, y, vcell);
        }
        let inner_w = node.w.saturating_sub(2);
        let inner_h = node.h.saturating_sub(2);
        for (i, line) in node.lines.iter().take(inner_h).enumerate() {
            let pad = inner_w.saturating_sub(text_width(line)) / 2;
            let y = node.y + 1 + i;
            let mut col = pad;
            for ch in line.chars() {
                let cw = char_width(ch);
                for dx in 0..cw {
                    let x = node.x + 1 + col + dx;
                    if x < node.x + node.w - 1 {
                        set_cell(
                            grid,
                            x,
                            y,
                            Cell {
                                ch,
                                tone: AsciiTone::Box,
                                solid: true,
                                continuation: dx > 0,
                                is_edge: false,
                            },
                        );
                    }
                }
                col += cw;
            }
        }
    }
}

/// 生成一条边的正交折线路径（TD 竖向 / LR 横向）。
fn edge_path(from: &PlacedNode, to: &PlacedNode, label: Option<&str>, vertical: bool) -> EdgePath {
    let label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\n', " "));
    if vertical {
        let sx = from.cx();
        let sy = from.bottom() + 1;
        let tx = to.cx();
        let ty = to.y.saturating_sub(1);
        let mid = if ty > sy { (sy + ty) / 2 } else { sy + 1 };
        let waypoints = if sx == tx {
            vec![(sx, sy), (sx, mid), (tx, ty)]
        } else {
            vec![(sx, sy), (sx, mid), (tx, mid), (tx, ty)]
        };
        EdgePath {
            waypoints,
            label,
            vertical: true,
            source_id: from.id.clone(),
            target_cx: to.cx(),
            prefer_left: false,
        }
    } else {
        let sx = from.x + from.w;
        let sy = from.mid_y();
        let tx = to.x.saturating_sub(1);
        let ty = to.mid_y();
        let mid = if tx > sx { (sx + tx) / 2 } else { sx + 1 };
        let waypoints = if sy == ty {
            vec![(sx, sy), (mid, sy), (tx, ty)]
        } else {
            vec![(sx, sy), (mid, sy), (mid, ty), (tx, ty)]
        };
        EdgePath {
            waypoints,
            label,
            vertical: false,
            source_id: from.id.clone(),
            target_cx: to.cx(),
            prefer_left: false,
        }
    }
}

/// 半开区间填充一段正交线，避免共享拐角产生伪三通。
fn rasterize_segment(
    cells: &mut HashSet<(usize, usize)>,
    x1: usize,
    y1: usize,
    x2: usize,
    y2: usize,
) {
    if x1 == x2 {
        let (top, bottom) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
        for y in top..bottom {
            cells.insert((x1, y));
        }
    } else if y1 == y2 {
        let (left, right) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
        for x in left..right {
            cells.insert((x, y1));
        }
    }
}

fn resolve_edge_char(up: bool, down: bool, left: bool, right: bool) -> char {
    match (up, down, left, right) {
        (true, true, true, true) => '┼',
        (true, true, true, false) => '┤',
        (true, true, false, true) => '├',
        (true, false, true, true) => '┴',
        (false, true, true, true) => '┬',
        (true, true, false, false) => V,
        (false, false, true, true) => H,
        (true, false, true, false) => '┘',
        (true, false, false, true) => '└',
        (false, true, true, false) => '┐',
        (false, true, false, true) => '┌',
        (true, false, false, false) | (false, true, false, false) => V,
        _ => H,
    }
}

fn draw_edges(grid: &mut [Vec<Cell>], graph: &Graph, nodes: &[PlacedNode], vertical: bool) {
    let by_id: HashMap<&str, &PlacedNode> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut paths = Vec::new();
    for edge in &graph.edges {
        let (Some(from), Some(to)) = (by_id.get(edge.from.as_str()), by_id.get(edge.to.as_str()))
        else {
            continue;
        };
        paths.push(edge_path(from, to, edge.label.as_deref(), vertical));
    }
    // 同一源的多条带标签出边：按目标列有序分配左右，避免 Yes / No 放反。
    let mut by_source: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, path) in paths.iter().enumerate() {
        if path.label.is_some() {
            by_source
                .entry(path.source_id.clone())
                .or_default()
                .push(idx);
        }
    }
    for indices in by_source.values_mut() {
        indices.sort_by_key(|&idx| paths[idx].target_cx);
        let left_count = indices.len().div_ceil(2);
        for (pos, &idx) in indices.iter().enumerate() {
            paths[idx].prefer_left = pos < left_count;
        }
    }
    let height = grid.len();
    let width = grid.first().map_or(0, |row| row.len());

    // 所有边共享一个格集合：半开区间 + 显式端点，拐角只接收一侧邻居。
    let mut edge_cells: HashSet<(usize, usize)> = HashSet::new();
    for path in &paths {
        for pair in path.waypoints.windows(2) {
            rasterize_segment(&mut edge_cells, pair[0].0, pair[0].1, pair[1].0, pair[1].1);
        }
        for &pt in &path.waypoints {
            edge_cells.insert(pt);
        }
    }
    edge_cells.retain(|&(x, y)| y < height && x < width && !grid[y][x].solid);

    // 统一按四邻解析成框线字符，避免不同边交叉处出现成串 `┼`。
    for &(x, y) in &edge_cells {
        let up = y > 0 && edge_cells.contains(&(x, y - 1));
        let down = y + 1 < height && edge_cells.contains(&(x, y + 1));
        let left = x > 0 && edge_cells.contains(&(x - 1, y));
        let right = x + 1 < width && edge_cells.contains(&(x + 1, y));
        grid[y][x] = Cell {
            ch: resolve_edge_char(up, down, left, right),
            tone: AsciiTone::Edge,
            solid: false,
            continuation: false,
            is_edge: true,
        };
    }

    // 箭头覆盖终点，突出流向。
    for path in &paths {
        if let Some(&(x, y)) = path.waypoints.last()
            && y < height
            && x < width
            && !grid[y][x].solid
        {
            grid[y][x] = Cell {
                ch: if path.vertical {
                    ARROW_DOWN
                } else {
                    ARROW_RIGHT
                },
                tone: AsciiTone::Edge,
                solid: false,
                continuation: false,
                is_edge: true,
            };
        }
    }

    // 边标签放在竖线两侧或横线上方，不压节点框与连线。
    let mut used: HashSet<(usize, usize)> = HashSet::new();
    for path in &paths {
        let Some(text) = &path.label else {
            continue;
        };
        let w = text_width(text);
        for (x, y) in label_candidates(path, w, width, height) {
            if label_fits(grid, &edge_cells, &used, w, x, y) {
                draw_label_text(grid, text, x, y, &mut used);
                break;
            }
        }
    }
}

fn label_candidates(path: &EdgePath, w: usize, width: usize, height: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let wp = &path.waypoints;
    if wp.len() < 2 {
        return out;
    }
    if path.vertical {
        let (sx, sy) = wp[0];
        let mid = wp[1].1;
        let y = (sy + mid) / 2;
        let right = sx.saturating_add(2);
        let left = sx.saturating_sub(w.saturating_add(2));
        let (primary, secondary) = if path.prefer_left {
            (left, right)
        } else {
            (right, left)
        };
        out.push((primary, y));
        out.push((secondary, y));
        out.push((primary, sy));
        out.push((secondary, sy));
    } else {
        let (sx, y0) = wp[0];
        let (tx, y1) = wp[wp.len() - 1];
        let x = (sx + tx) / 2;
        out.push((x.saturating_sub(w / 2), y0.saturating_sub(1)));
        out.push((x.saturating_sub(w / 2), y1.saturating_sub(1)));
    }
    out.retain(|&(x, y)| y < height && x.saturating_add(w) <= width);
    out
}

fn label_fits(
    grid: &[Vec<Cell>],
    edge_cells: &HashSet<(usize, usize)>,
    used: &HashSet<(usize, usize)>,
    w: usize,
    x: usize,
    y: usize,
) -> bool {
    (x..x.saturating_add(w)).all(|col| {
        grid.get(y)
            .and_then(|row| row.get(col))
            .is_some_and(|cell| cell.ch == ' ' && !cell.solid && !cell.is_edge)
            && !edge_cells.contains(&(col, y))
            && !used.contains(&(col, y))
    })
}

fn draw_label_text(
    grid: &mut [Vec<Cell>],
    text: &str,
    start_x: usize,
    y: usize,
    used: &mut HashSet<(usize, usize)>,
) {
    let Some(row) = grid.get_mut(y) else {
        return;
    };
    let mut col = start_x;
    for ch in text.chars() {
        let cw = char_width(ch);
        for dx in 0..cw {
            let x = col + dx;
            if let Some(cell) = row.get_mut(x) {
                *cell = Cell {
                    ch,
                    tone: AsciiTone::Label,
                    solid: false,
                    continuation: dx > 0,
                    is_edge: false,
                };
                used.insert((x, y));
            }
        }
        col += cw;
    }
}

fn push_cell_span(spans: &mut Vec<AsciiSpan>, cell: Cell) {
    if cell.continuation {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.tone == cell.tone
    {
        last.text.push(cell.ch);
        return;
    }
    spans.push(AsciiSpan {
        text: cell.ch.to_string(),
        tone: cell.tone,
    });
}

fn grid_to_spans(grid: &[Vec<Cell>]) -> Vec<Vec<AsciiSpan>> {
    grid.iter()
        .map(|row| {
            let mut spans = Vec::new();
            for &cell in row {
                push_cell_span(&mut spans, cell);
            }
            spans
        })
        .collect()
}

fn add_row(grid: &mut Vec<Vec<Cell>>, width: usize) -> usize {
    grid.push(vec![Cell::default(); width]);
    grid.len() - 1
}

fn cell(ch: char, tone: AsciiTone) -> Cell {
    Cell {
        ch,
        tone,
        solid: false,
        continuation: false,
        is_edge: false,
    }
}

fn solid_cell(ch: char, tone: AsciiTone) -> Cell {
    Cell {
        ch,
        tone,
        solid: true,
        continuation: false,
        is_edge: false,
    }
}

fn paint_text(
    grid: &mut [Vec<Cell>],
    y: usize,
    start_x: usize,
    text: &str,
    tone: AsciiTone,
    solid: bool,
) {
    let Some(row) = grid.get_mut(y) else {
        return;
    };
    if text.is_empty() {
        return;
    }
    let mut col = start_x;
    for ch in text.chars() {
        let cw = char_width(ch);
        if col + cw > row.len() {
            break;
        }
        for dx in 0..cw {
            row[col + dx] = Cell {
                ch,
                tone,
                solid,
                continuation: dx > 0,
                is_edge: false,
            };
        }
        col += cw;
    }
}

fn paint_centered(
    grid: &mut [Vec<Cell>],
    y: usize,
    center_x: usize,
    text: &str,
    tone: AsciiTone,
    solid: bool,
) {
    let x = center_x.saturating_sub(text_width(text) / 2);
    paint_text(grid, y, x, text, tone, solid);
}

fn paint_hline(
    grid: &mut [Vec<Cell>],
    y: usize,
    start: usize,
    end: usize,
    ch: char,
    tone: AsciiTone,
) {
    let width = grid.first().map_or(0, Vec::len);
    for x in start..end.min(width) {
        set_cell(grid, x, y, cell(ch, tone));
    }
}

/// 按显示宽度截断文本，绝不截出半个全角字符。
fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let cw = char_width(ch);
        if width + cw > max_width {
            break;
        }
        out.push(ch);
        width += cw;
    }
    out
}

fn paint_box_border(
    grid: &mut [Vec<Cell>],
    y: usize,
    x: usize,
    w: usize,
    bc: BoxChars,
    tone: AsciiTone,
) {
    let mut top = solid_cell(' ', tone);
    top.ch = bc.tl;
    set_cell(grid, x, y, top);
    let mut tr = top;
    tr.ch = bc.tr;
    set_cell(grid, x + w - 1, y, tr);
    let hcell = solid_cell(H, tone);
    for col in (x + 1)..(x + w - 1) {
        set_cell(grid, col, y, hcell);
    }
}

/// Timeline 字符画：竖向时间轴 + 分组标题 + 事件框。
fn render_timeline_ascii(data: &TimelineData, max_cols: usize) -> Option<Vec<Vec<AsciiSpan>>> {
    if data.events.is_empty() {
        return None;
    }
    let max_cols = max_cols.clamp(30, 160);
    let axis_x = 2usize;
    let box_x = 5usize;
    let box_max_w = max_cols.saturating_sub(box_x + 2).max(7);
    let inner_max = box_max_w.saturating_sub(4).max(1);
    let mut grid = Vec::new();

    if let Some(title) = data
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let y = add_row(&mut grid, max_cols);
        paint_centered(&mut grid, y, max_cols / 2, title, AsciiTone::Box, true);
        let y = add_row(&mut grid, max_cols);
        paint_hline(&mut grid, y, 0, max_cols, '─', AsciiTone::Muted);
    }

    let mut current_section: Option<&str> = None;
    for (idx, event) in data.events.iter().enumerate() {
        if event.section.as_deref() != current_section {
            current_section = event.section.as_deref();
            if let Some(sec) = current_section.map(str::trim).filter(|s| !s.is_empty()) {
                let y = add_row(&mut grid, max_cols);
                let head = format!("━ {sec} ");
                paint_text(&mut grid, y, axis_x, &head, AsciiTone::BoxBorder, true);
                paint_hline(
                    &mut grid,
                    y,
                    axis_x + text_width(&head),
                    max_cols,
                    '━',
                    AsciiTone::Muted,
                );
                set_cell(&mut grid, axis_x, y, cell('┣', AsciiTone::Edge));
            }
        }

        // 时间点行，加粗圆点 + 强调色时间标签。
        let y = add_row(&mut grid, max_cols);
        set_cell(&mut grid, axis_x, y, solid_cell('●', AsciiTone::BoxBorder));
        paint_text(
            &mut grid,
            y,
            axis_x + 3,
            event.time.trim(),
            AsciiTone::Label,
            true,
        );

        let mut lines = Vec::new();
        for item in &event.events {
            lines.extend(wrap_label(item.trim(), inner_max));
        }
        let content_w = lines.iter().map(|l| text_width(l)).max().unwrap_or(0);
        let box_w = (content_w + 4).clamp(7, box_max_w);
        let bc = BoxChars {
            tl: '╭',
            tr: '╮',
            bl: '╰',
            br: '╯',
        };

        let y = add_row(&mut grid, max_cols);
        set_cell(&mut grid, axis_x, y, solid_cell(V, AsciiTone::Edge));
        paint_box_border(&mut grid, y, box_x, box_w, bc, AsciiTone::BoxBorder);
        for line in &lines {
            let y = add_row(&mut grid, max_cols);
            set_cell(&mut grid, axis_x, y, solid_cell(V, AsciiTone::Edge));
            set_cell(&mut grid, box_x, y, solid_cell(V, AsciiTone::BoxBorder));
            set_cell(
                &mut grid,
                box_x + box_w - 1,
                y,
                solid_cell(V, AsciiTone::BoxBorder),
            );
            paint_text(&mut grid, y, box_x + 2, line, AsciiTone::Box, true);
        }
        let y = add_row(&mut grid, max_cols);
        set_cell(&mut grid, axis_x, y, solid_cell(V, AsciiTone::Edge));
        paint_box_border(
            &mut grid,
            y,
            box_x,
            box_w,
            BoxChars {
                tl: '╰',
                tr: '╯',
                bl: '╰',
                br: '╯',
            },
            AsciiTone::BoxBorder,
        );

        if idx + 1 < data.events.len() {
            let y = add_row(&mut grid, max_cols);
            set_cell(&mut grid, axis_x, y, solid_cell(V, AsciiTone::Edge));
        }
    }
    Some(grid_to_spans(&grid))
}

/// GitGraph 字符画：分支泳道 + 提交圆点 + 合并折线 + 标签。
fn render_gitgraph_ascii(data: &GitGraphData, max_cols: usize) -> Option<Vec<Vec<AsciiSpan>>> {
    if data.commits.is_empty() {
        return None;
    }
    let max_cols = max_cols.clamp(30, 160);
    let mut branches: Vec<String> = Vec::new();
    for branch in &data.branches {
        if !branches.contains(&branch.name) {
            branches.push(branch.name.clone());
        }
    }
    for commit in &data.commits {
        if !branches.contains(&commit.branch) {
            branches.push(commit.branch.clone());
        }
    }
    if branches.is_empty() {
        return None;
    }
    let lane = 4usize;
    let lane_x = |idx: usize| idx * lane + 1;
    let label_x = branches.len() * lane + 1;
    let label_max = max_cols.saturating_sub(label_x).max(10);
    let mut grid = Vec::new();

    // 分支名横向排成一行图例：中文分支名不受 4 列泳道宽度限制。
    let y = add_row(&mut grid, max_cols);
    paint_text(&mut grid, y, 0, "分支:", AsciiTone::Muted, false);
    let mut bx = text_width("分支:") + 2;
    for name in &branches {
        let entry = format!("{name}  ");
        if bx + text_width(&entry) > max_cols {
            break;
        }
        paint_text(&mut grid, y, bx, &entry, AsciiTone::Label, true);
        bx += text_width(&entry);
    }
    let y = add_row(&mut grid, max_cols);
    for (idx, name) in branches.iter().enumerate() {
        if name == &data.main_branch || idx == 0 {
            set_cell(&mut grid, lane_x(idx), y, solid_cell(V, AsciiTone::Edge));
        }
    }
    paint_text(
        &mut grid,
        y,
        label_x,
        "提交 / 标签",
        AsciiTone::Muted,
        false,
    );

    let mut created: HashSet<String> = HashSet::from([data.main_branch.clone()]);
    let mut id_branch: HashMap<String, String> = HashMap::new();
    for commit in &data.commits {
        let col = branches
            .iter()
            .position(|name| name == &commit.branch)
            .unwrap_or(0);
        let y = add_row(&mut grid, max_cols);

        for (idx, name) in branches.iter().enumerate() {
            if created.contains(name) {
                set_cell(&mut grid, lane_x(idx), y, solid_cell(V, AsciiTone::Edge));
            }
        }
        // 新分支优先从提交父节点所在泳道引出，其次从最近的活跃泳道引出。
        if !created.contains(&commit.branch) {
            let parent_branch = commit
                .parents
                .first()
                .and_then(|pid| id_branch.get(pid))
                .cloned();
            let parent_col = parent_branch
                .as_deref()
                .and_then(|name| branches.iter().position(|b| b == name))
                .or_else(|| (0..col).rev().find(|&idx| created.contains(&branches[idx])));
            if let Some(pc) = parent_col {
                let (x1, x2) = (lane_x(pc), lane_x(col));
                let (left, right) = if x1 < x2 { (x1, x2) } else { (x2, x1) };
                let ch = if pc < col { '├' } else { '┤' };
                set_cell(&mut grid, x1, y, solid_cell(ch, AsciiTone::Edge));
                for x in (left + 1)..right {
                    set_cell(&mut grid, x, y, solid_cell(H, AsciiTone::Edge));
                }
            }
            created.insert(commit.branch.clone());
        }
        // 合并提交：从被合并分支泳道连横线到当前分支。
        // parser 对 `merge X tag: "..."` 只记录 X + tag 前缀的 parent，用 message 兜底解析源分支。
        if commit.commit_type == GitGraphCommitType::Merge {
            let merged = commit.parents[1..]
                .iter()
                .find_map(|pid| id_branch.get(pid))
                .and_then(|name| name.split_whitespace().next())
                .map(str::to_string)
                .or_else(|| {
                    commit
                        .message
                        .as_deref()
                        .and_then(|m| m.strip_prefix("merged branch "))
                        .and_then(|m| m.split_once(" into "))
                        .and_then(|(from, _)| from.split_whitespace().next())
                        .map(str::to_string)
                });
            if let Some(merged) = merged
                && let Some(mc) = branches.iter().position(|name| name == &merged)
                && mc != col
            {
                let (from, to, start_ch) = if mc < col {
                    (lane_x(mc), lane_x(col), '├')
                } else {
                    (lane_x(mc), lane_x(col), '┤')
                };
                let (left, right) = if from < to { (from, to) } else { (to, from) };
                set_cell(&mut grid, from, y, solid_cell(start_ch, AsciiTone::Edge));
                for x in (left + 1)..right {
                    set_cell(&mut grid, x, y, solid_cell(H, AsciiTone::Edge));
                }
            }
        }

        let dot = match commit.commit_type {
            GitGraphCommitType::Merge => '◉',
            GitGraphCommitType::Reverse => '✕',
            GitGraphCommitType::Highlight => '◎',
            GitGraphCommitType::CherryPick => '❖',
            GitGraphCommitType::Normal => '●',
        };
        set_cell(
            &mut grid,
            lane_x(col),
            y,
            solid_cell(dot, AsciiTone::BoxBorder),
        );

        let mut label = commit.id.clone();
        if !commit.tags.is_empty() {
            label.push_str(&format!(" [{}]", commit.tags.join(", ")));
        }
        match commit.commit_type {
            GitGraphCommitType::Reverse => label.push_str(" (REVERSE)"),
            GitGraphCommitType::Highlight => label.push_str(" (HIGHLIGHT)"),
            _ => {}
        }
        paint_text(
            &mut grid,
            y,
            label_x,
            &truncate_to_width(&label, label_max),
            AsciiTone::Box,
            true,
        );
        id_branch.insert(commit.id.clone(), commit.branch.clone());
    }
    Some(grid_to_spans(&grid))
}

/// XYChart 字符画：带刻度坐标轴、柱状图、折线图与图例。
fn render_xychart_ascii(data: &XYChartData, max_cols: usize) -> Option<Vec<Vec<AsciiSpan>>> {
    if data.x_axis_categories.is_empty() || data.series.is_empty() {
        return None;
    }
    let max_cols = max_cols.clamp(30, 160);
    let mut grid = Vec::new();

    if let Some(title) = data
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let y = add_row(&mut grid, max_cols);
        paint_centered(&mut grid, y, max_cols / 2, title, AsciiTone::Box, true);
        let y = add_row(&mut grid, max_cols);
        paint_hline(&mut grid, y, 0, max_cols, '─', AsciiTone::Muted);
    }
    if let Some(y_label) = data
        .y_axis_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let y = add_row(&mut grid, max_cols);
        paint_text(&mut grid, y, 0, y_label, AsciiTone::Label, true);
    }

    let min = data.y_axis_min.unwrap_or(0.0);
    let mut max = data.y_axis_max.unwrap_or(f32::NEG_INFINITY);
    for series in &data.series {
        for &value in &series.values {
            max = max.max(value);
        }
    }
    if !max.is_finite() || max <= min {
        max = min + 100.0;
    }

    let plot_h = 9usize;
    let tick_steps = 4usize;
    let tick_label_max = format!("{:.0}", max).len();
    let plot_x = (tick_label_max + 3).max(5);
    let n = data.x_axis_categories.len();
    let slot = ((max_cols.saturating_sub(plot_x + 2)) / n.max(1)).clamp(4, 16);
    let plot_w = (slot * n).min(max_cols.saturating_sub(plot_x));
    let plot_y = grid.len();

    let y_of = |value: f32| -> usize {
        let ratio = ((value - min) / (max - min)).clamp(0.0, 1.0);
        let row_from_top = (ratio * (plot_h - 1) as f32).round() as usize;
        plot_y + plot_h - 1 - row_from_top
    };

    for row in 0..plot_h {
        let y = add_row(&mut grid, max_cols);
        let is_bottom = row + 1 == plot_h;
        let tick = if is_bottom || row % ((plot_h - 1) / tick_steps).max(1) == 0 {
            let value = min + (max - min) * (plot_h - 1 - row) as f32 / (plot_h - 1) as f32;
            Some(format!("{:.0}", value))
        } else {
            None
        };
        if let Some(label) = tick {
            paint_text(
                &mut grid,
                y,
                plot_x.saturating_sub(label.len() + 2),
                &label,
                AsciiTone::Muted,
                false,
            );
            set_cell(
                &mut grid,
                plot_x - 1,
                y,
                solid_cell(if is_bottom { '└' } else { '┤' }, AsciiTone::Edge),
            );
        } else {
            set_cell(&mut grid, plot_x - 1, y, solid_cell(V, AsciiTone::Edge));
        }
        if is_bottom {
            paint_hline(&mut grid, y, plot_x, plot_x + plot_w, H, AsciiTone::Edge);
        }
    }

    let bottom_y = plot_y + plot_h - 1;
    let bar_indices: Vec<usize> = data
        .series
        .iter()
        .enumerate()
        .filter(|(_, s)| s.kind == XYSeriesKind::Bar)
        .map(|(idx, _)| idx)
        .collect();
    for (bi, &si) in bar_indices.iter().enumerate() {
        let fill = if bi % 2 == 0 { '▒' } else { '░' };
        for (cat, &value) in data.series[si].values.iter().enumerate().take(n) {
            let top = y_of(value);
            let x = plot_x + cat * slot + 1 + bi.min(slot.saturating_sub(2));
            for y in top..bottom_y {
                set_cell(&mut grid, x, y, solid_cell(fill, AsciiTone::Box));
                if bar_indices.len() == 1 && x + 1 < plot_x + (cat + 1) * slot {
                    set_cell(&mut grid, x + 1, y, solid_cell(fill, AsciiTone::Box));
                }
            }
        }
    }

    const LINE_MARKS: [char; 5] = ['●', '◆', '▲', '◇', '×'];
    let mut line_no = 0usize;
    for series in &data.series {
        if series.kind != XYSeriesKind::Line {
            continue;
        }
        let mark = LINE_MARKS[line_no % LINE_MARKS.len()];
        line_no += 1;
        let mut prev: Option<(usize, usize)> = None;
        for (cat, &value) in series.values.iter().enumerate().take(n) {
            let cx = plot_x + cat * slot + slot / 2;
            let cy = y_of(value);
            if let Some((px, py)) = prev {
                let delta = cy as isize - py as isize;
                let rising = delta < 0;
                let end_x = cx.min(plot_x + plot_w);
                let mut last_y = py;
                for x in (px + 1)..end_x {
                    let t = (x - px) as f32 / (cx - px).max(1) as f32;
                    let y = (py as isize + (delta as f32 * t).round() as isize)
                        .clamp(plot_y as isize, bottom_y as isize)
                        as usize;
                    let ch = if y != last_y {
                        if rising { '╱' } else { '╲' }
                    } else {
                        '─'
                    };
                    set_cell(&mut grid, x, y, cell(ch, AsciiTone::Edge));
                    last_y = y;
                }
            }
            set_cell(&mut grid, cx, cy, solid_cell(mark, AsciiTone::BoxBorder));
            prev = Some((cx, cy));
        }
    }

    let y = add_row(&mut grid, max_cols);
    for (cat, label) in data.x_axis_categories.iter().enumerate().take(n) {
        let cx = plot_x + cat * slot + slot / 2;
        paint_centered(
            &mut grid,
            y,
            cx,
            &truncate_to_width(label.trim(), slot.saturating_sub(1)),
            AsciiTone::Muted,
            false,
        );
    }

    let mut legend: Vec<(char, String)> = Vec::new();
    let mut bi = 0;
    let mut li = 0;
    for series in &data.series {
        let (mark, name) = match series.kind {
            XYSeriesKind::Bar => {
                bi += 1;
                (
                    if bi % 2 == 1 { '▒' } else { '░' },
                    series.label.clone().unwrap_or_else(|| "柱状".to_string()),
                )
            }
            XYSeriesKind::Line => {
                let mark = LINE_MARKS[li % LINE_MARKS.len()];
                li += 1;
                (
                    mark,
                    series.label.clone().unwrap_or_else(|| "折线".to_string()),
                )
            }
        };
        legend.push((mark, name));
    }
    if legend.iter().any(|(_, name)| !name.is_empty()) {
        let y = add_row(&mut grid, max_cols);
        let mut x = plot_x;
        for (mark, name) in legend {
            let entry = format!("{mark} {name}");
            if x + text_width(&entry) > max_cols {
                break;
            }
            paint_text(&mut grid, y, x, &entry, AsciiTone::Label, true);
            x += text_width(&entry) + 3;
        }
    }
    Some(grid_to_spans(&grid))
}

const QUADRANT_MARKS: [char; 20] = [
    '①', '②', '③', '④', '⑤', '⑥', '⑦', '⑧', '⑨', '⑩', '⑪', '⑫', '⑬', '⑭', '⑮', '⑯', '⑰', '⑱', '⑲',
    '⑳',
];

fn quadrant_mark(index: usize) -> String {
    if index < QUADRANT_MARKS.len() {
        QUADRANT_MARKS[index].to_string()
    } else {
        format!("[{}]", index + 1)
    }
}

/// Quadrant 字符画：十字坐标轴 + 四象限标签 + 编号散点 + 图例。
fn render_quadrant_ascii(data: &QuadrantData, max_cols: usize) -> Option<Vec<Vec<AsciiSpan>>> {
    if data.points.is_empty() {
        return None;
    }
    let max_cols = max_cols.clamp(36, 160);
    let mut grid = Vec::new();

    if let Some(title) = data
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let y = add_row(&mut grid, max_cols);
        paint_centered(&mut grid, y, max_cols / 2, title, AsciiTone::Box, true);
    }

    let plot_w = (max_cols.saturating_sub(4)).clamp(24, 64);
    let x0 = max_cols.saturating_sub(plot_w) / 2;
    let plot_h = 11usize;
    let center_x = x0 + plot_w / 2;

    if let Some(top) = data
        .y_axis_top
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let y = add_row(&mut grid, max_cols);
        paint_centered(&mut grid, y, center_x, top, AsciiTone::Label, true);
    }
    let left_label = data
        .x_axis_left
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let right_label = data
        .x_axis_right
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let left_w = left_label.map(text_width).unwrap_or(0);
    let right_w = right_label.map(text_width).unwrap_or(0);
    let axis_left_start = (x0 + left_w + 2).min(center_x.saturating_sub(2));
    let axis_right_end = max_cols.saturating_sub(right_w + 2).max(center_x + 2);

    let axis_top = grid.len();
    for row in 0..plot_h {
        let y = add_row(&mut grid, max_cols);
        if row == plot_h / 2 {
            paint_hline(
                &mut grid,
                y,
                axis_left_start,
                axis_right_end,
                H,
                AsciiTone::Edge,
            );
            set_cell(&mut grid, center_x, y, solid_cell('┼', AsciiTone::Edge));
        } else {
            set_cell(&mut grid, center_x, y, solid_cell(V, AsciiTone::Edge));
        }
    }
    let axis_mid = axis_top + plot_h / 2;
    if let Some(left) = left_label {
        paint_text(&mut grid, axis_mid, x0, left, AsciiTone::Muted, false);
    }
    if let Some(right) = right_label {
        paint_text(
            &mut grid,
            axis_mid,
            max_cols.saturating_sub(right_w),
            right,
            AsciiTone::Muted,
            false,
        );
    }
    if let Some(bottom) = data
        .y_axis_bottom
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let y = add_row(&mut grid, max_cols);
        paint_centered(&mut grid, y, center_x, bottom, AsciiTone::Label, true);
    }

    // 象限标签放在各自象限的靠外角落，避免遮挡散点。
    let half_w = plot_w / 2;
    let q_positions: [(usize, usize); 4] = [
        (axis_top + 1, center_x + 2),                        // q1 右上
        (axis_top + 1, center_x.saturating_sub(2)),          // q2 左上（右对齐）
        (axis_top + plot_h - 3, center_x.saturating_sub(2)), // q3 左下（右对齐）
        (axis_top + plot_h - 3, center_x + 2),               // q4 右下
    ];
    for (idx, label) in data.quadrant_labels.iter().enumerate() {
        let Some(label) = label.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let (y, anchor) = q_positions[idx];
        let lines = wrap_label(label, half_w.saturating_sub(3).max(2));
        for (line_no, line) in lines.iter().take(2).enumerate() {
            let w = text_width(line);
            let x = if idx == 1 || idx == 2 {
                anchor.saturating_sub(w)
            } else {
                anchor
            };
            paint_text(&mut grid, y + line_no, x, line, AsciiTone::Muted, false);
        }
    }

    for (idx, point) in data.points.iter().enumerate() {
        let mut px = x0 + (point.x.clamp(0.0, 1.0) * plot_w as f32).round() as usize;
        let mut py =
            axis_top + ((1.0 - point.y.clamp(0.0, 1.0)) * (plot_h - 1) as f32).round() as usize;
        px = px.clamp(x0 + 1, x0 + plot_w - 1);
        py = py.clamp(axis_top + 1, axis_top + plot_h - 2);
        if px == center_x {
            px = px.saturating_add(1).min(x0 + plot_w - 1);
        }
        if py == axis_mid {
            py = py.saturating_sub(1).max(axis_top + 1);
        }
        let mark = quadrant_mark(idx);
        set_cell(&mut grid, px, py, solid_cell('◆', AsciiTone::BoxBorder));
        // 编号紧贴散点右侧，无空间时放在左侧。
        if px + 1 + text_width(&mark) < x0 + plot_w {
            paint_text(&mut grid, py, px + 1, &mark, AsciiTone::Label, true);
        } else {
            paint_text(
                &mut grid,
                py,
                px.saturating_sub(text_width(&mark) + 1),
                &mark,
                AsciiTone::Label,
                true,
            );
        }
    }

    let y = add_row(&mut grid, max_cols);
    paint_hline(&mut grid, y, 0, max_cols, '─', AsciiTone::Muted);
    let mut row_x = 0usize;
    let mut row_y = add_row(&mut grid, max_cols);
    for (idx, point) in data.points.iter().enumerate() {
        let mark = quadrant_mark(idx);
        let entry = format!(
            "{mark} {} ({:.2}, {:.2})",
            truncate_to_width(point.label.trim(), 18),
            point.x,
            point.y
        );
        let entry_w = text_width(&entry);
        if row_x > 0 && row_x + entry_w + 2 > max_cols {
            row_y = add_row(&mut grid, max_cols);
            row_x = 0;
        }
        paint_text(&mut grid, row_y, row_x, &entry, AsciiTone::Box, true);
        row_x += entry_w + 2;
    }
    Some(grid_to_spans(&grid))
}

/// Pie 字符画：按占比绘制水平比例条与数值/百分比图例。
fn render_pie_ascii(
    slices: &[PieSlice],
    title: Option<&str>,
    show_data: bool,
    max_cols: usize,
) -> Option<Vec<Vec<AsciiSpan>>> {
    if slices.is_empty() {
        return None;
    }
    let max_cols = max_cols.clamp(30, 160);
    let mut grid = Vec::new();
    if let Some(title) = title.map(str::trim).filter(|s| !s.is_empty()) {
        let y = add_row(&mut grid, max_cols);
        paint_centered(&mut grid, y, max_cols / 2, title, AsciiTone::Box, true);
        let y = add_row(&mut grid, max_cols);
        paint_hline(&mut grid, y, 0, max_cols, '─', AsciiTone::Muted);
    }
    let total: f32 = slices.iter().map(|s| s.value.max(0.0)).sum();
    let total = if total > 0.0 { total } else { 1.0 };
    let label_w = slices
        .iter()
        .map(|s| text_width(s.label.trim()))
        .max()
        .unwrap_or(0)
        .clamp(4, 20);
    let value_w = 12usize;
    let bar_x = label_w + value_w + 3;
    let bar_w = max_cols.saturating_sub(bar_x + 1).max(6);
    const FILLS: [char; 4] = ['█', '▓', '▒', '░'];

    for (idx, slice) in slices.iter().enumerate() {
        let y = add_row(&mut grid, max_cols);
        let label = truncate_to_width(slice.label.trim(), label_w);
        paint_text(&mut grid, y, 0, &label, AsciiTone::Box, true);
        let pct = slice.value.max(0.0) / total * 100.0;
        let value = if show_data {
            format!("{:>5.0} ({:>3.0}%)", slice.value, pct)
        } else {
            format!("{:>10.0}%", pct)
        };
        paint_text(
            &mut grid,
            y,
            label_w + 2,
            &truncate_to_width(&value, value_w),
            AsciiTone::Label,
            true,
        );
        let cells = if slice.value > 0.0 {
            ((slice.value / total * bar_w as f32).round() as usize).clamp(1, bar_w)
        } else {
            0
        };
        fill_hline(
            &mut grid,
            y,
            bar_x,
            bar_x + cells,
            FILLS[idx % FILLS.len()],
            AsciiTone::Edge,
        );
    }
    Some(grid_to_spans(&grid))
}

fn fill_hline(
    grid: &mut [Vec<Cell>],
    y: usize,
    start: usize,
    end: usize,
    ch: char,
    tone: AsciiTone,
) {
    let width = grid.first().map_or(0, Vec::len);
    for x in start..end.min(width) {
        set_cell(grid, x, y, solid_cell(ch, tone));
    }
}

#[cfg(all(test, feature = "mermaid-render"))]
mod tests {
    use super::*;

    fn as_text(lines: &[Vec<AsciiSpan>]) -> String {
        lines
            .iter()
            .map(|line| line.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn flowchart_renders_boxes_arrows_and_labels() {
        let source = "flowchart TD\n    A[Start] --> B{Decision}\n    B -->|Yes| C[Action A]\n    B -->|No| D[Action B]\n";
        let lines = render_mermaid_ascii(source, 80).expect("should render flowchart");
        let text = as_text(&lines);
        assert!(text.contains("Start"), "{text}");
        assert!(text.contains("Decision"), "{text}");
        assert!(text.contains("Action A"), "{text}");
        assert!(text.contains("Yes"), "{text}");
        assert!(text.contains("▼"), "{text}");
        assert!(text.contains('┌') || text.contains('╭'), "{text}");
        assert!(
            text.find("Start").unwrap() < text.find("Decision").unwrap(),
            "{text}"
        );
    }

    #[test]
    fn chinese_labels_keep_full_width_in_boxes() {
        let source = "flowchart LR\n    开始[用户进入结算页] --> 确认[确认订单]\n";
        let lines = render_mermaid_ascii(source, 80).expect("should render Chinese flowchart");
        let text = as_text(&lines);
        assert!(text.contains("用户进入结算页"), "{text}");
        assert!(text.contains("确认订单"), "{text}");
        assert!(text.contains('▶'), "{text}");
    }

    #[test]
    fn wide_flowchart_still_renders_ascii() {
        let src = "flowchart LR\n    开始([用户进入结算页]) --> 地址{收货地址完整?}\n    地址 -->|是| 确认[确认订单]\n    地址 -->|否| 引导[引导填写地址] --> 确认\n    确认 --> 优惠券{可用优惠券?}\n    优惠券 -->|有| 选用[选用优惠券] --> 提交\n    优惠券 -->|无| 提交[提交支付]\n    classDef good fill:#e8f5e9,stroke:#2e7d32\n    classDef warn fill:#fff3e0,stroke:#ef6c00\n    class 开始,确认 good\n    class 引导,提交 warn";
        let lines = render_mermaid_ascii(src, 120).expect("wide flowchart should render");
        let text = as_text(&lines);
        assert!(text.contains("用户进入结算"), "{text}");
        assert!(text.contains("可用优惠券"), "{text}");
        assert!(text.contains('▶'), "{text}");
    }

    #[test]
    fn unsupported_diagram_returns_none() {
        assert!(render_mermaid_ascii("sankey-beta\nA,1\nB,2", 80).is_none());
    }

    #[test]
    fn td_branch_labels_and_merges_stay_symmetric() {
        let source = "flowchart TD\n    A[Start] --> B{Decision}\n    B -->|Yes| C[Action A]\n    B -->|No| D[Action B]\n    C --> E[End]\n    D --> E";
        let lines = render_mermaid_ascii(source, 120).expect("td flowchart");
        let rows: Vec<String> = lines
            .iter()
            .map(|line| as_text(std::slice::from_ref(line)))
            .collect();
        let text = rows.join("\n");
        // Yes / No 分列主干两侧，不压线、不与框重叠。
        let label_row = rows
            .iter()
            .find(|row| row.contains("Yes") || row.contains("No"))
            .expect("branch labels");
        let yes = label_row.find("Yes").expect("Yes label");
        let no = label_row.find("No").expect("No label");
        let stem = label_row.find('│').expect("branch stem");
        assert!(yes < stem && stem < no, "{label_row}");
        assert!(text.contains('┴'), "分叉点应画 T 型 Junction: {text}");
        assert!(text.contains('┬'), "会合点应画 T 型 Junction: {text}");
        assert!(text.contains('▼'), "{text}");
        // 首层与末层在 120 列视口内水平居中（左侧有明显留白，且与末层中心对齐）。
        let start_row = rows.iter().find(|row| row.contains("Start")).unwrap();
        let end_row = rows.iter().find(|row| row.contains("End")).unwrap();
        let start_left = start_row.len() - start_row.trim_start().len();
        assert!((40..=60).contains(&start_left), "{start_row}");
        let start_center = start_row.find("Start").unwrap() + 2;
        let end_center = end_row.find("End").unwrap() + 1;
        assert!(
            (start_center as isize - end_center as isize).abs() <= 8,
            "{start_row}\n{end_row}"
        );
    }

    #[test]
    fn state_diagram_marks_virtual_nodes_and_edges() {
        let src = "stateDiagram-v2\n    [*] --> 构建中\n    构建中 --> 测试调度 : 构建成功\n    state fork_state <<fork>>\n    测试调度 --> fork_state\n    fork_state --> 单元测试\n    fork_state --> 静态扫描\n    state join_state <<join>>\n    单元测试 --> join_state\n    静态扫描 --> join_state\n    join_state --> 部署\n    部署 --> [*]";
        let lines = render_mermaid_ascii(src, 80).expect("state diagram ascii");
        let text: String = lines
            .iter()
            .map(|line| line.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains('●'), "{text}");
        assert!(text.contains('◎'), "{text}");
        assert!(text.contains('◆'), "{text}");
        assert!(text.contains('▼'), "{text}");
        assert!(text.contains("构建成功"), "{text}");
        assert!(lines.iter().flatten().any(|s| s.tone == AsciiTone::Edge));
    }

    #[test]
    fn timeline_renders_sections_years_and_events() {
        let src = "timeline\n    title 电商平台发展历程\n    section 起步期\n        2021 : 上线单体商城 : 支持基础下单\n        2022 : 拆分订单与库存服务\n    section 成长期\n        2023 : 引入微服务网关 : 建立数据仓库\n";
        let lines = render_mermaid_ascii(src, 80).expect("timeline ascii");
        let text = as_text(&lines);
        assert!(text.contains("电商平台发展历程"), "{text}");
        assert!(text.contains("起步期"), "{text}");
        assert!(text.contains("成长期"), "{text}");
        assert!(text.contains("2021"), "{text}");
        assert!(text.contains("上线单体商城"), "{text}");
        assert!(text.contains("支持基础下单"), "{text}");
        assert!(text.contains('●'), "{text}");
        assert!(text.contains('│'), "{text}");
        assert!(
            text.find("上线单体商城").unwrap() < text.find("引入微服务网关").unwrap(),
            "{text}"
        );
    }

    #[test]
    fn gitgraph_renders_lanes_branches_and_merges() {
        let src = "gitGraph\n    commit id: \"初始化\"\n    branch develop\n    checkout develop\n    commit id: \"订单模块\"\n    checkout main\n    merge develop tag: \"v1.0.0\"\n    commit id: \"启动 v1.1\"\n";
        let lines = render_mermaid_ascii(src, 80).expect("gitgraph ascii");
        let text = as_text(&lines);
        assert!(text.contains("main"), "{text}");
        assert!(text.contains("develop"), "{text}");
        assert!(text.contains("初始化"), "{text}");
        assert!(text.contains("订单模块"), "{text}");
        assert!(text.contains("v1.0.0"), "{text}");
        assert!(text.contains('●'), "{text}");
        assert!(text.contains('◉'), "{text}");
        assert!(text.contains('├'), "{text}");
    }

    #[test]
    fn xychart_renders_axes_bars_and_lines() {
        let src = "xychart-beta\n    title \"月度销售额（万元）\"\n    x-axis [1月, 2月, 3月, 4月, 5月, 6月]\n    y-axis \"销售额\" 0 --> 120\n    bar [65, 55, 80, 78, 95, 110]\n    line [65, 55, 80, 78, 95, 110]\n";
        let lines = render_mermaid_ascii(src, 80).expect("xychart ascii");
        let text = as_text(&lines);
        assert!(text.contains("月度销售额"), "{text}");
        assert!(text.contains("销售额"), "{text}");
        assert!(text.contains("1月"), "{text}");
        assert!(text.contains("6月"), "{text}");
        assert!(text.contains("120"), "{text}");
        assert!(text.contains('▒'), "{text}");
        assert!(text.contains('┤'), "{text}");
        assert!(text.contains('└'), "{text}");
    }

    #[test]
    fn quadrant_renders_axes_labels_and_numbered_points() {
        let src = "quadrantChart\n    title 需求价值矩阵\n    x-axis 低紧迫性 --> 高紧迫性\n    y-axis 低价值 --> 高价值\n    quadrant-1 立即安排\n    quadrant-2 规划排期\n    quadrant-3 择机处理\n    quadrant-4 考虑放弃\n    库存超卖修复: [0.85, 0.9]\n    大促页面性能: [0.7, 0.75]\n";
        let lines = render_mermaid_ascii(src, 80).expect("quadrant ascii");
        let text = as_text(&lines);
        for expected in [
            "需求价值矩阵",
            "高价值",
            "低价值",
            "低紧迫性",
            "高紧迫性",
            "立即安排",
            "规划排期",
            "库存超卖修复",
            "大促页面性能",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(text.contains('┼'), "{text}");
        assert!(text.contains('◆'), "{text}");
        assert!(text.contains('①'), "{text}");
    }

    #[test]
    fn pie_renders_proportion_bars() {
        let src = "pie showData\n    title 订单渠道分布\n    \"移动端 App\" : 45\n    \"微信小程序\" : 25\n";
        let lines = render_mermaid_ascii(src, 80).expect("pie ascii");
        let text = as_text(&lines);
        assert!(text.contains("订单渠道分布"), "{text}");
        assert!(text.contains("移动端 App"), "{text}");
        assert!(text.contains("64%"), "{text}");
        assert!(text.contains('█'), "{text}");
    }
}
