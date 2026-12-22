//! 文本统计：字数、字符数与阅读时长。
//!
//! 桌面状态栏与 Web 编辑器共用同一套口径，避免两端显示不一致。
//! 纯函数、无平台依赖，可在 wasm 下编译。

/// 判断字符是否为中日韩文字（含韩文谚文）。
pub(crate) fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        // 中日韩统一表意文字
        0x4E00..=0x9FFF
        // 中日韩统一表意文字扩展区 A
        | 0x3400..=0x4DBF
        // 中日韩统一表意文字扩展区 B
        | 0x20000..=0x2A6DF
        // 中日韩兼容表意文字
        | 0xF900..=0xFAFF
        // 中日韩部首补充／康熙部首
        | 0x2E80..=0x2EFF
        | 0x2F00..=0x2FDF
        // 平假名／片假名（日文）
        | 0x3040..=0x309F
        | 0x30A0..=0x30FF
        // 谚文音节（韩文）
        | 0xAC00..=0xD7AF
    )
}

/// 统计中英混排文本的字数：CJK 每字计 1，连续拉丁字母 / 数字计 1 词。
pub(crate) fn word_count(text: &str) -> usize {
    let mut count = 0;
    let mut in_latin_word = false;

    for ch in text.chars() {
        if is_cjk_char(ch) {
            if in_latin_word {
                count += 1;
                in_latin_word = false;
            }
            count += 1;
        } else if ch.is_whitespace() {
            if in_latin_word {
                count += 1;
                in_latin_word = false;
            }
        } else {
            in_latin_word = true;
        }
    }
    if in_latin_word {
        count += 1;
    }
    count
}

/// 统计非空白字符数（按 Unicode 标量计），与字数口径互补。
pub(crate) fn char_count(text: &str) -> usize {
    text.chars().filter(|ch| !ch.is_whitespace()).count()
}

/// 按字数估算阅读时长（分钟）：中文阅读约每分钟 300 字，非空文档至少 1 分钟。
pub(crate) fn reading_minutes(words: usize) -> usize {
    if words == 0 { 0 } else { words.div_ceil(300) }
}

#[cfg(test)]
mod tests {
    use super::{char_count, is_cjk_char, reading_minutes, word_count};

    #[test]
    fn word_count_matches_legacy_behavior() {
        assert_eq!(word_count(""), 0);
        assert_eq!(word_count("hello world"), 2);
        assert_eq!(word_count("你好世界"), 4);
        assert_eq!(word_count("hello 世界"), 3);
        assert_eq!(word_count("你好 world foo"), 4);
        assert_eq!(word_count("  hello   world  "), 2);
        assert_eq!(word_count("   "), 0);
    }

    #[test]
    fn char_count_ignores_whitespace() {
        assert_eq!(char_count(""), 0);
        assert_eq!(char_count("  hello 世界 \n"), 7);
        assert_eq!(char_count("a\tb\nc"), 3);
    }

    #[test]
    fn reading_minutes_rounds_up() {
        assert_eq!(reading_minutes(0), 0);
        assert_eq!(reading_minutes(1), 1);
        assert_eq!(reading_minutes(300), 1);
        assert_eq!(reading_minutes(301), 2);
        assert_eq!(reading_minutes(900), 3);
    }

    #[test]
    fn cjk_ranges_cover_kana_and_hangul() {
        assert!(is_cjk_char('汉'));
        assert!(is_cjk_char('あ'));
        assert!(is_cjk_char('한'));
        assert!(!is_cjk_char('a'));
        assert!(!is_cjk_char('1'));
    }
}
