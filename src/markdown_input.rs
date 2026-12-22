//! 输入时的 Markdown 结构识别：有序列表前缀与管道表格行（桌面 / Web 共用规则）。
//!
//! Web 编辑器在 `input` / `Enter` 时用这些纯函数判断是否把输入转换成列表或表格，
//! 桌面端也复用同一套前缀口径，避免两端对 `3. `、`| a | b |` 的理解不一致。

// Web 侧是唯一调用方，桌面只跑单测。
#![cfg_attr(not(target_family = "wasm"), allow(dead_code))]

/// 识别有序列表前缀 `N. `，返回（前缀字节长度, 起始号）。
pub(crate) fn ordered_list_prefix(value: &str) -> Option<(usize, u64)> {
    let (digits, _) = value.split_once(". ")?;
    if digits.is_empty() || digits.len() > 9 || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let start = digits.parse::<u64>().ok()?;
    Some((digits.len() + 2, start))
}

/// 解析管道表格行 `| a | b |`（也接受省略首尾竖线的 `a | b`）。
///
/// 单元格内的 `\|` 还原为字面 `|`，空行与不含竖线的文本返回 `None`。
pub(crate) fn parse_pipe_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let trimmed = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed)
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            current.push('|');
            chars.next();
        } else if ch == '|' {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_string());
    if cells.iter().all(|cell| cell.is_empty()) {
        return None;
    }
    Some(cells)
}

/// 一行是否为表格分隔行（`| --- | :---: |` 等，至少一个单元格且每格都是对齐标记）。
pub(crate) fn is_table_divider_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim();
            let core = cell.trim_matches(':');
            core.len() >= 3
                && core.chars().all(|ch| ch == '-')
                && cell.chars().filter(|ch| *ch == ':').count() <= 2
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_prefix_accepts_any_start_number() {
        assert_eq!(ordered_list_prefix("1. 第一"), Some((3, 1)));
        assert_eq!(ordered_list_prefix("3. "), Some((3, 3)));
        assert_eq!(ordered_list_prefix("12. 十二"), Some((4, 12)));
        assert_eq!(ordered_list_prefix("a. 字母"), None);
        assert_eq!(ordered_list_prefix("1.2 版本"), None);
        assert_eq!(ordered_list_prefix("- 列表"), None);
        assert_eq!(ordered_list_prefix("1234567890. 过大"), None);
    }

    #[test]
    fn pipe_rows_split_and_unescape_cells() {
        assert_eq!(
            parse_pipe_row("| 甲 | 乙 |"),
            Some(vec!["甲".to_string(), "乙".to_string()])
        );
        assert_eq!(
            parse_pipe_row("a | b"),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(
            parse_pipe_row(r"| a \| b | c |"),
            Some(vec!["a | b".to_string(), "c".to_string()])
        );
        assert_eq!(parse_pipe_row("|  |  |"), None);
        assert_eq!(parse_pipe_row("普通段落"), None);
    }

    #[test]
    fn divider_rows_require_alignment_cells() {
        let cells = |line: &str| parse_pipe_row(line).expect("应解析出单元格");
        assert!(is_table_divider_row(&cells("| --- | :---: |")));
        assert!(is_table_divider_row(&cells("--- | ---:")));
        assert!(!is_table_divider_row(&cells("| --- | 内容 |")));
        assert!(!is_table_divider_row(&cells("| - |")));
    }
}
