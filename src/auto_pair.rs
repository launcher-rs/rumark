//! 成对符号自动补全：桌面与 Web 共用的配对规则。
//!
//! 输入起始符号时自动补上闭合符号并把光标放在中间；有选区时用一对符号包住
//! 选中文本；右侧已经是同一闭合符号时直接跳过，而不是重复插入。

/// 起始符号对应的闭合符号（同字符对如反引号、引号返回自身）。
pub(crate) fn closing_for(opening: char) -> Option<char> {
    match opening {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '`' => Some('`'),
        '"' => Some('"'),
        '$' => Some('$'),
        _ => None,
    }
}

/// 是否为可跳过的闭合符号。
pub(crate) fn is_closing(ch: char) -> bool {
    matches!(ch, ')' | ']' | '}' | '`' | '"' | '$')
}

/// 单字符输入时的补全决策。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PairAction {
    /// 插入起始符 + 闭合符，光标留在中间。
    InsertPair { close: char },
    /// 用一对符号包住选中文本。
    Wrap { close: char },
    /// 右侧已是闭合符号：光标跳过它。
    SkipOver,
}

/// 计算补全动作。
///
/// `typed` 是本次输入的文本（必须恰好一个字符）；`selected` 是选区文本
/// （无选区传 `None`）；`next` 是光标右侧紧邻字符（未知传 `None`）。
/// 右侧是普通文字时不补闭合，避免在已有文本中间插入多余符号。
pub(crate) fn decide(
    typed: &str,
    selected: Option<&str>,
    next: Option<char>,
) -> Option<PairAction> {
    let mut chars = typed.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if selected.is_some_and(|text| !text.is_empty()) {
        let close = closing_for(ch)?;
        return Some(PairAction::Wrap { close });
    }
    // 反引号既可能是起始符也是闭合符：不自动配对/跳过，原样插入。
    // 否则行首输入 ``` 时第一个补成一对、第二个跳过、第三个又补一对，
    // 结果只能得到 2 个或 4 个反引号，很难正好打出 3 个围栏。
    if ch == '`' {
        return None;
    }
    if is_closing(ch) && next == Some(ch) {
        return Some(PairAction::SkipOver);
    }
    let close = closing_for(ch)?;
    if next.is_some_and(|next| !next.is_whitespace() && !is_closing(next)) {
        return None;
    }
    Some(PairAction::InsertPair { close })
}

#[cfg(test)]
mod tests {
    use super::{PairAction, decide};

    #[test]
    fn inserts_pair_at_line_end_or_whitespace() {
        assert_eq!(
            decide("(", None, None),
            Some(PairAction::InsertPair { close: ')' })
        );
        assert_eq!(
            decide("[", None, Some(' ')),
            Some(PairAction::InsertPair { close: ']' })
        );
        assert_eq!(
            decide("{", None, Some('}')),
            Some(PairAction::InsertPair { close: '}' })
        );
        // 右侧是普通文字：不补闭合。
        assert_eq!(decide("(", None, Some('a')), None);
        // 不是起始符号或输入多于一个字符：不处理。
        assert_eq!(decide("a", None, None), None);
        assert_eq!(decide("()", None, None), None);
    }

    #[test]
    fn wraps_selection_with_matching_pair() {
        assert_eq!(
            decide("(", Some("文本"), None),
            Some(PairAction::Wrap { close: ')' })
        );
        assert_eq!(
            decide("`", Some("code"), None),
            Some(PairAction::Wrap { close: '`' })
        );
        // 空选区按无选区处理。
        assert_eq!(
            decide("(", Some(""), None),
            Some(PairAction::InsertPair { close: ')' })
        );
        // 没有闭合符号可配的字符不处理。
        assert_eq!(decide("-", Some("文本"), None), None);
    }

    #[test]
    fn skips_over_existing_closing_symbol() {
        assert_eq!(decide(")", None, Some(')')), Some(PairAction::SkipOver));
        assert_eq!(decide("\"", None, Some('"')), Some(PairAction::SkipOver));
        // 不是闭合符号时照常补全。
        assert_eq!(
            decide("(", None, Some(')')),
            Some(PairAction::InsertPair { close: ')' })
        );
    }

    #[test]
    fn backticks_insert_literally_for_code_fences() {
        // 连续输入反引号时不做配对/跳过：三次输入都原样插入，结果正好是 ```。
        assert_eq!(decide("`", None, None), None);
        assert_eq!(decide("`", None, Some('`')), None);
        assert_eq!(decide("`", None, Some('a')), None);
        // 选中文本时仍可用反引号包成行内代码。
        assert_eq!(
            decide("`", Some("code"), None),
            Some(PairAction::Wrap { close: '`' })
        );
    }
}
