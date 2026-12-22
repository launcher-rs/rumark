//! 正文目录标记 `[TOC]`：桌面与 Web 共用的识别、条目结构与导出渲染。
//!
//! 编辑器把恰好为 `[TOC]` 的普通段落渲染成随标题自动更新的目录，
//! 聚焦时仍显示源码；导出时在该位置生成目录列表。

// 目录条目收集在桌面由块运行时完成，Web 与导出用其余函数。
#![cfg_attr(not(target_family = "wasm"), allow(dead_code))]

/// 目录标记文本（大小写不敏感，允许首尾空白）。
pub(crate) const TOC_MARKER: &str = "[TOC]";

/// 目录中的一个标题条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TocEntry {
    /// 标题级别 1..=6。
    pub(crate) level: u8,
    /// 标题纯文本。
    pub(crate) text: String,
}

/// 判断段落文本是否为目录标记。
pub(crate) fn is_toc_marker(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case(TOC_MARKER)
}

/// 把标题序列压成带层级的目录条目（跳过空标题，级别钳制 1..=6）。
pub(crate) fn entries_from_headings<'a>(
    headings: impl IntoIterator<Item = (u8, &'a str)>,
) -> Vec<TocEntry> {
    headings
        .into_iter()
        .filter_map(|(level, text)| {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (!text.is_empty()).then_some(TocEntry {
                level: level.clamp(1, 6),
                text,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_toc_marker_case_insensitively() {
        assert!(is_toc_marker("[TOC]"));
        assert!(is_toc_marker("  [toc] "));
        assert!(!is_toc_marker("[TOC] 目录"));
        assert!(!is_toc_marker(""));
    }

    #[test]
    fn builds_entries_normalizing_whitespace() {
        let entries = entries_from_headings([
            (1, "标题一"),
            (2, "  小节  A "),
            (3, "更深"),
            (2, "小节 B"),
            (1, "标题二"),
        ]);
        assert_eq!(
            entries,
            vec![
                TocEntry {
                    level: 1,
                    text: "标题一".into()
                },
                TocEntry {
                    level: 2,
                    text: "小节 A".into()
                },
                TocEntry {
                    level: 3,
                    text: "更深".into()
                },
                TocEntry {
                    level: 2,
                    text: "小节 B".into()
                },
                TocEntry {
                    level: 1,
                    text: "标题二".into()
                },
            ]
        );
    }

    #[test]
    fn skips_empty_headings_and_clamps_levels() {
        let entries = entries_from_headings([(0, "零级"), (9, ""), (9, "九级")]);
        assert_eq!(
            entries,
            vec![
                TocEntry {
                    level: 1,
                    text: "零级".into()
                },
                TocEntry {
                    level: 6,
                    text: "九级".into()
                },
            ]
        );
    }
}
