//! YAML Front Matter 识别、保留与顶层字段操作。
//!
//! 只识别文档开头的 `---` 围栏：首行必须是 `---`，以 `---` 或 `...` 闭合，
//! 中间内容需呈现顶层 YAML 映射（至少一个 `key:` 行，且没有散文式行），
//! 避免把「分隔线 + 正文 + 分隔线」误判为元数据。原文逐字节保留，
//! 编辑正文后保存不改写 YAML，保证静态站点 / 博客工具的元数据不丢失。

// Web 端只需识别与剥离 Front Matter，字段面板与增删操作仅桌面端使用。
#![cfg_attr(target_family = "wasm", allow(dead_code))]

use std::ops::Range;

/// 从 Markdown 文本开头切出的 Front Matter。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrontMatterText<'a> {
    /// 原文（含起止分隔符，不含结尾换行；行尾统一为 `\n`）。
    pub raw: String,
    /// 闭合分隔符之后的正文。
    pub body: &'a str,
}

/// Front Matter 顶层字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Field {
    /// 字段名（冒号前的原始文本，已去首尾空白）。
    pub key: String,
    /// 字段值（冒号后的单行文本；块标量等保留原始标记）。
    pub value: String,
    /// 字段在 YAML 正文中的行范围（含起始行、不含结束行；续行计入本字段）。
    pub line_range: Range<usize>,
}

impl Field {
    /// 是否带续行（多行值、嵌套映射、列表等）。
    pub(crate) fn is_multiline(&self) -> bool {
        self.line_range.len() > 1
    }

    /// 渲染用摘要：普通单行值原样展示，空值 / 块标量用省略号占位。
    pub(crate) fn summary(&self) -> String {
        let value = self.value.trim();
        if value.is_empty() || matches!(value, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            "…".to_string()
        } else {
            value.to_string()
        }
    }
}

/// 一行在原文中的字节切片位置。
struct LineSlice {
    /// 行首字节偏移。
    start: usize,
    /// 行内容结束偏移（不含 `\r` / `\n`）。
    content_end: usize,
    /// 下一行起始偏移（含跳过的换行）。
    next_start: usize,
}

/// 把文本切成行切片（兼容 CRLF）。
fn line_slices(markdown: &str) -> Vec<LineSlice> {
    let bytes = markdown.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            let mut content_end = index;
            if content_end > start && bytes[content_end - 1] == b'\r' {
                content_end -= 1;
            }
            lines.push(LineSlice {
                start,
                content_end,
                next_start: index + 1,
            });
            start = index + 1;
        }
        index += 1;
    }
    let mut content_end = bytes.len();
    if content_end > start && bytes[content_end - 1] == b'\r' {
        content_end -= 1;
    }
    lines.push(LineSlice {
        start,
        content_end,
        next_start: bytes.len(),
    });
    lines
}

/// 是否为起始分隔符行（仅允许行尾空白）。
fn is_opening(line: &str) -> bool {
    line.trim_end_matches([' ', '\t', '\r']) == "---"
}

/// 是否为闭合分隔符行（`---` 或 `...`）。
fn is_closing(line: &str) -> bool {
    let trimmed = line.trim_end_matches([' ', '\t', '\r']);
    trimmed == "---" || trimmed == "..."
}

/// 解析顶层字段行，返回 `(key, value)`。
fn parse_field_line(line: &str) -> Option<(String, String)> {
    let trimmed_end = line.trim_end_matches([' ', '\t', '\r']);
    if trimmed_end.is_empty()
        || trimmed_end.starts_with(' ')
        || trimmed_end.starts_with('\t')
        || trimmed_end.starts_with('#')
        || trimmed_end == "-"
        || trimmed_end.starts_with("- ")
        || trimmed_end.starts_with("-\t")
    {
        return None;
    }
    let colon = trimmed_end.find(':')?;
    if colon == 0 {
        return None;
    }
    let key = trimmed_end[..colon].trim();
    if key.is_empty() || key.starts_with('[') || key.starts_with('{') {
        return None;
    }
    let rest = &trimmed_end[colon + 1..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    Some((key.to_string(), rest.trim().to_string()))
}

/// 校验分隔符之间的内容是否像 YAML 映射，而非普通 Markdown 正文。
fn looks_like_yaml(lines: &[&str]) -> bool {
    let mut has_mapping = false;
    for line in lines {
        let trimmed_end = line.trim_end_matches([' ', '\t', '\r']);
        if trimmed_end.trim().is_empty() {
            continue;
        }
        if trimmed_end.starts_with(' ') || trimmed_end.starts_with('\t') {
            continue;
        }
        if trimmed_end.starts_with('#') {
            continue;
        }
        if trimmed_end == "-" || trimmed_end.starts_with("- ") || trimmed_end.starts_with("-\t") {
            continue;
        }
        if parse_field_line(trimmed_end).is_some() {
            has_mapping = true;
            continue;
        }
        return false;
    }
    has_mapping
}

/// 在一组行内容中寻找闭合分隔符并校验内容，返回闭合行下标。
fn find_close(contents: &[&str]) -> Option<usize> {
    let first = *contents.first()?;
    if !is_opening(first) {
        return None;
    }
    let mut close = None;
    for (index, line) in contents.iter().enumerate().skip(1) {
        if is_closing(line) {
            close = Some(index);
            break;
        }
    }
    let close = close?;
    if !looks_like_yaml(&contents[1..close]) {
        return None;
    }
    Some(close)
}

/// 从 Markdown 文本开头切出 Front Matter。
pub(crate) fn split(markdown: &str) -> Option<FrontMatterText<'_>> {
    let slices = line_slices(markdown);
    let contents: Vec<&str> = slices
        .iter()
        .map(|slice| &markdown[slice.start..slice.content_end])
        .collect();
    let close = find_close(&contents)?;
    let raw = contents[..=close].join("\n");
    let body = &markdown[slices[close].next_start..];
    Some(FrontMatterText { raw, body })
}

/// 剥离开头的 Front Matter，返回正文；不存在时原样返回。
pub(crate) fn strip(markdown: &str) -> &str {
    split(markdown).map_or(markdown, |front| front.body)
}

/// 从行切片开头识别 Front Matter，返回原文与正文起始行下标。
pub(crate) fn split_lines(lines: &[String], start: usize) -> Option<(String, usize)> {
    let contents: Vec<&str> = lines[start..].iter().map(String::as_str).collect();
    let close = find_close(&contents)?;
    let raw = contents[..=close].join("\n");
    Some((raw, start + close + 1))
}

/// 从 Front Matter 原文中取出 YAML 正文行（不含起止分隔符）。
fn raw_yaml_lines<'a, 'b>(lines: &'b [&'a str]) -> Option<&'b [&'a str]> {
    if lines.len() < 2 {
        return None;
    }
    if !is_opening(lines[0]) || !is_closing(lines[lines.len() - 1]) {
        return None;
    }
    Some(&lines[1..lines.len() - 1])
}

/// 解析 Front Matter 原文中的顶层字段。
///
/// 仅做结构切分，不解析 YAML 语义：顶层 `key: value` 行开启一个字段，
/// 其后的缩进行、空行、注释行与列表行都视为该字段的续行。
pub(crate) fn parse_fields(raw: &str) -> Vec<Field> {
    let lines: Vec<&str> = raw.split('\n').collect();
    let Some(yaml_lines) = raw_yaml_lines(&lines) else {
        return Vec::new();
    };
    let mut fields = Vec::new();
    let mut current: Option<(usize, String, String)> = None;
    for (index, line) in yaml_lines.iter().enumerate() {
        if let Some((key, value)) = parse_field_line(line) {
            if let Some((start, key, value)) = current.take() {
                fields.push(Field {
                    key,
                    value,
                    line_range: start..index,
                });
            }
            current = Some((index, key, value));
        }
    }
    if let Some((start, key, value)) = current {
        fields.push(Field {
            key,
            value,
            line_range: start..yaml_lines.len(),
        });
    }
    fields
}

/// 在 Front Matter 原文末尾追加一行字段，返回新原文与插入行末尾的光标字节偏移。
pub(crate) fn append_field(raw: &str, key: &str, value: &str) -> (String, usize) {
    let line = if value.is_empty() {
        format!("{key}:")
    } else {
        format!("{key}: {value}")
    };
    let mut lines: Vec<String> = raw.split('\n').map(ToOwned::to_owned).collect();
    if lines.len() < 2 || !is_opening(&lines[0]) || !is_closing(&lines[lines.len() - 1]) {
        let mut out = raw.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&line);
        let caret = out.len();
        return (out, caret);
    }
    let closing_index = lines.len() - 1;
    lines.insert(closing_index, line.clone());
    let caret = lines[..closing_index]
        .iter()
        .map(|entry| entry.len() + 1)
        .sum::<usize>()
        + line.len();
    (lines.join("\n"), caret)
}

/// 从 Front Matter 的 `tags` 字段提取标签（桌面 / Web 共用）。
///
/// 支持行内列表 `[a, b]`、逗号或空白分隔的字符串、块列表续行
/// （`tags:` 后每行 `- a`），标签前的 `#` 与引号会被去掉，并按不区分大小写去重。
pub(crate) fn document_tags(markdown: &str) -> Vec<String> {
    let Some(front) = split(markdown) else {
        return Vec::new();
    };
    let fields = parse_fields(&front.raw);
    let Some(field) = fields
        .iter()
        .find(|field| field.key.eq_ignore_ascii_case("tags"))
    else {
        return Vec::new();
    };
    let lines: Vec<&str> = front.raw.split('\n').collect();
    if lines.len() < 2 {
        return Vec::new();
    }
    let yaml = &lines[1..lines.len() - 1];
    let Some(field_lines) = yaml.get(field.line_range.clone()) else {
        return Vec::new();
    };

    let mut tags: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        for candidate in raw.split(',') {
            let candidate = candidate.trim();
            // 带引号的整段视为一个标签（允许空格），否则按空白再切分。
            let quoted = candidate.starts_with('"') || candidate.starts_with('\'');
            let pieces: Vec<&str> = if quoted {
                vec![candidate]
            } else {
                candidate.split_whitespace().collect()
            };
            for piece in pieces {
                let tag = piece
                    .trim()
                    .trim_matches(['"', '\''])
                    .trim()
                    .trim_start_matches('#')
                    .trim()
                    .trim_matches(['"', '\''])
                    .trim();
                if tag.is_empty() {
                    continue;
                }
                let key = tag.to_lowercase();
                if !seen.contains(&key) {
                    seen.push(key);
                    tags.push(tag.to_string());
                }
            }
        }
    };

    for (index, line) in field_lines.iter().enumerate() {
        let mut content = line.trim();
        if index == 0 {
            // 首行是 `tags: 值`：去掉键名，只留值。
            content = content
                .split_once(':')
                .map(|(_, rest)| rest.trim())
                .unwrap_or(content);
        } else {
            content = content
                .strip_prefix("- ")
                .or_else(|| content.strip_prefix("-\t"))
                .unwrap_or(content)
                .trim();
        }
        let content = content.trim_start_matches('[').trim_end_matches(']');
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        push(content);
    }
    tags
}

/// 删除指定下标的顶层字段（含其续行），返回新原文；下标越界或格式不合法时返回 `None`。
pub(crate) fn remove_field(raw: &str, index: usize) -> Option<String> {
    let mut lines: Vec<String> = raw.split('\n').map(ToOwned::to_owned).collect();
    if lines.len() < 2 || !is_opening(&lines[0]) || !is_closing(&lines[lines.len() - 1]) {
        return None;
    }
    let fields = parse_fields(raw);
    let field = fields.get(index)?;
    let remove_start = 1 + field.line_range.start;
    let remove_end = 1 + field.line_range.end;
    lines.drain(remove_start..remove_end);
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::{
        Field, append_field, document_tags, parse_fields, remove_field, split, split_lines, strip,
    };

    #[test]
    fn splits_basic_front_matter_and_keeps_raw() {
        let markdown = "---\ntitle: 标题\ntags: [rust, markdown]\n---\n\n# 正文\n";
        let front = split(markdown).expect("应识别 Front Matter");
        assert_eq!(front.raw, "---\ntitle: 标题\ntags: [rust, markdown]\n---");
        assert_eq!(front.body, "\n# 正文\n");
        assert_eq!(strip(markdown), "\n# 正文\n");
    }

    #[test]
    fn supports_dots_closing_and_crlf() {
        let markdown = "---\r\ntitle: x\r\n...\r\nbody";
        let front = split(markdown).expect("应识别 `...` 闭合");
        assert_eq!(front.raw, "---\ntitle: x\n...");
        assert_eq!(front.body, "body");
    }

    #[test]
    fn rejects_separator_and_prose_lookalikes() {
        assert!(split("---\n---").is_none(), "空内容不应视为 Front Matter");
        assert!(
            split("---\n\n普通段落\n\n---\n").is_none(),
            "无映射键的正文不应视为 Front Matter"
        );
        assert!(
            split("---\ntitle: x\n普通段落没有冒号\n---\n").is_none(),
            "混入散文行时应拒绝"
        );
        assert!(split("---\ntitle: x\n").is_none(), "缺少闭合分隔符");
        assert!(
            split(" \n---\ntitle: x\n---\n").is_none(),
            "Front Matter 必须在文档第一行"
        );
    }

    #[test]
    fn split_lines_reports_next_line_after_closing() {
        let lines: Vec<String> = "---\ntitle: x\n---\nbody"
            .split('\n')
            .map(ToOwned::to_owned)
            .collect();
        let (raw, next) = split_lines(&lines, 0).expect("应识别 Front Matter");
        assert_eq!(raw, "---\ntitle: x\n---");
        assert_eq!(next, 3);
    }

    #[test]
    fn parses_top_level_fields_with_continuations() {
        let raw = "---\n# 注释\ntitle: 标题\ntags:\n  - rust\n  - markdown\ndate: 2026-12-22\n---";
        let fields = parse_fields(raw);
        assert_eq!(
            fields,
            vec![
                Field {
                    key: "title".to_string(),
                    value: "标题".to_string(),
                    line_range: 1..2,
                },
                Field {
                    key: "tags".to_string(),
                    value: String::new(),
                    line_range: 2..5,
                },
                Field {
                    key: "date".to_string(),
                    value: "2026-12-22".to_string(),
                    line_range: 5..6,
                },
            ]
        );
        assert!(fields[1].is_multiline());
        assert_eq!(fields[1].summary(), "…");
        assert_eq!(fields[0].summary(), "标题");
    }

    #[test]
    fn append_and_remove_fields_roundtrip() {
        let raw = "---\ntitle: x\n---";
        let (added, caret) = append_field(raw, "draft", "false");
        assert_eq!(added, "---\ntitle: x\ndraft: false\n---");
        assert_eq!(caret, "---\ntitle: x\ndraft: false".len());
        let removed = remove_field(&added, 1).expect("应能删除字段");
        assert_eq!(removed, raw);
        assert!(remove_field(&added, 9).is_none());
    }

    #[test]
    fn document_tags_parses_inline_and_block_forms() {
        assert_eq!(
            document_tags("---\ntags: [Rust, markdown, \"#写作\"]\n---\n正文"),
            vec!["Rust", "markdown", "写作"]
        );
        assert_eq!(
            document_tags("---\ntags: rust, 写作 笔记\n---\n"),
            vec!["rust", "写作", "笔记"]
        );
        assert_eq!(
            document_tags("---\ntitle: x\ntags:\n  - rust\n  - 笔记\n  - rust\ndate: 2026\n---"),
            vec!["rust", "笔记"]
        );
        assert_eq!(document_tags("# 没有元数据\n"), Vec::<String>::new());
        assert_eq!(document_tags("---\ntitle: x\n---\n"), Vec::<String>::new());
    }

    #[test]
    fn remove_field_drops_continuation_lines() {
        let raw = "---\ntitle: x\ntags:\n  - a\n  - b\ndraft: true\n---";
        let removed = remove_field(raw, 1).expect("应能删除带续行的字段");
        assert_eq!(removed, "---\ntitle: x\ndraft: true\n---");
    }
}
