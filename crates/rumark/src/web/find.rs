//! 查找/替换的纯文本匹配逻辑。
//!
//! 编辑器里的可见文本按 UTF-16 偏移定位（与 DOM Range、textarea selection 一致）。
//! 这里只在调用方给出的文本上算出命中区间，具体选中与替换由调用方完成，
//! 因此 live 的 DOM 与 source 的 textarea 可以共用同一套匹配规则。

/// 查找选项。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
}

/// 单个命中：UTF-16 偏移上的半开区间 `[start, end)`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub start: u32,
    pub end: u32,
}

/// 在 `text` 中查找 `needle` 的所有非重叠命中。
///
/// 空模式返回空结果，避免高亮整个文档。大小写不敏感时逐字符比较 unicode
/// 小写形式，长度不一致时退化为逐字符比较，保证偏移始终按 UTF-16 累加。
pub fn find_all(text: &str, needle: &str, options: FindOptions) -> Vec<Match> {
    if needle.is_empty() {
        return Vec::new();
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let pattern: Vec<u16> = needle.encode_utf16().collect();
    let folded: Vec<u16> = if options.case_sensitive {
        pattern.clone()
    } else {
        String::from_utf16_lossy(&pattern)
            .to_lowercase()
            .encode_utf16()
            .collect()
    };
    if folded.is_empty() || folded.len() > units.len() {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut index = 0usize;
    while index + folded.len() <= units.len() {
        let matched = (0..folded.len()).all(|offset| {
            let actual = units[index + offset];
            if options.case_sensitive {
                actual == folded[offset]
            } else {
                let ch = char::from_u32(actual as u32)
                    .unwrap_or('\0')
                    .to_lowercase()
                    .next();
                ch.map(|c| (c as u32) as u16) == Some(folded[offset])
            }
        });
        if matched && (!options.whole_word || is_word_boundary(&units, index, folded.len())) {
            result.push(Match {
                start: index as u32,
                end: (index + folded.len()) as u32,
            });
            index += folded.len();
        } else {
            index += 1;
        }
    }
    result
}

/// 判断匹配区间两侧是否都不是单词字符（字母、数字、下划线）。
fn is_word_boundary(units: &[u16], start: usize, len: usize) -> bool {
    let before = start
        .checked_sub(1)
        .and_then(|index| char::from_u32(units[index] as u32))
        .is_none_or(|ch| !is_word_char(ch));
    let after = units
        .get(start + len)
        .and_then(|unit| char::from_u32(*unit as u32))
        .is_none_or(|ch| !is_word_char(ch));
    before && after
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// 从光标的 UTF-16 偏移选出「下一个」命中的索引：优先光标之后的第一个，
/// 没有则回卷到开头。用于 Enter / Ctrl+G 的连续查找。
pub fn next_index(matches: &[Match], caret: u32, backwards: bool) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    if backwards {
        matches
            .iter()
            .rposition(|m| (m.start as u64) < caret as u64)
            .or(Some(matches.len() - 1))
    } else {
        matches
            .iter()
            .position(|m| (m.start as u64) >= caret as u64)
            .or(Some(0))
    }
}

#[cfg(test)]
mod tests {
    use super::{FindOptions, find_all, next_index};

    #[test]
    fn finds_case_insensitive_and_reports_utf16_offsets() {
        let matches = find_all("abcABC 中文中文", "abc", FindOptions::default());
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].start, 0);
        assert_eq!(matches[1].start, 3);
        let cjk = find_all("中文中文", "文", FindOptions::default());
        assert_eq!(cjk.len(), 2);
        assert_eq!(cjk[0].start, 1);
        assert_eq!(cjk[1].start, 3);
    }

    #[test]
    fn case_sensitive_and_whole_word() {
        let all = find_all("Foo foo", "foo", FindOptions::default());
        assert_eq!(all.len(), 2);
        let sensitive = find_all(
            "Foo foo",
            "foo",
            FindOptions {
                case_sensitive: true,
                whole_word: false,
            },
        );
        assert_eq!(sensitive.len(), 1);
        assert_eq!(sensitive[0].start, 4);
        let word = find_all(
            "foo foobar barfoo foo",
            "foo",
            FindOptions {
                case_sensitive: false,
                whole_word: true,
            },
        );
        assert_eq!(word.len(), 2);
        assert_eq!(word[0].start, 0);
        assert_eq!(word[1].start, 18);
    }

    #[test]
    fn empty_needle_and_next_wrap() {
        assert!(find_all("abc", "", FindOptions::default()).is_empty());
        let matches = find_all("a a a", "a", FindOptions::default());
        assert_eq!(next_index(&matches, 0, false), Some(1));
        assert_eq!(next_index(&matches, 99, false), Some(0));
        assert_eq!(next_index(&matches, 99, true), Some(2));
    }
}
