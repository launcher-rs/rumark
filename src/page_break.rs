//! 手动分页标记：单独成段的 `[page-break]` 或 `\newpage` 在导出 / 打印中分页。
//!
//! 编辑器里它就是普通段落文本（可正常编辑、往返无损），只有在导出块模型
//! 与 Web 打印容器中才被解释为分页指令。

/// 判断段落文本是否为手动分页标记（大小写不敏感，允许首尾空白）。
pub(crate) fn is_page_break_marker(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "[page-break]" | "[pagebreak]" | "\\newpage" | "\\pagebreak"
    )
}

#[cfg(test)]
mod tests {
    use super::is_page_break_marker;

    #[test]
    fn recognizes_markers_case_insensitively() {
        assert!(is_page_break_marker("[page-break]"));
        assert!(is_page_break_marker("  \\newpage "));
        assert!(is_page_break_marker("\\PageBreak"));
        assert!(!is_page_break_marker("[page-break] 之后还有文字"));
        assert!(!is_page_break_marker(""));
        assert!(!is_page_break_marker("普通段落"));
    }
}
