//! 博客 / 静态站点发布：把当前文档写成带 Front Matter 的 Markdown 文件。
//!
//! 已有 Front Matter 的文档原样保留元数据；没有时补上标题与日期。
//! 文件名由标题生成安全 slug，写盘走 [`crate::atomic_file`]。

use std::path::{Path, PathBuf};

/// 标题转文件名 slug：保留字母数字与中日韩文字，空白转 `-`，其余标点丢弃。
pub(crate) fn slug_for(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    let mut pending_dash = false;
    for ch in title.chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(ch);
        } else if ch.is_whitespace() {
            pending_dash = true;
        }
    }
    let slug = slug.trim_matches(['-', '_']).to_string();
    let slug: String = slug.chars().take(80).collect();
    if slug.is_empty() {
        "untitled".to_string()
    } else {
        slug
    }
}

/// YAML 标量转义：含特殊字符或首尾空白时用双引号包裹。
fn yaml_scalar(value: &str) -> String {
    let needs_quotes = value.is_empty()
        || value != value.trim()
        || value.chars().any(|ch| {
            matches!(
                ch,
                ':' | '#'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | ','
                    | '&'
                    | '*'
                    | '!'
                    | '|'
                    | '>'
                    | '\''
                    | '"'
                    | '%'
                    | '@'
                    | '`'
            )
        });
    if needs_quotes {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

/// 确保文档带 Front Matter：已有元数据原样保留，否则补标题与日期。
pub(crate) fn with_front_matter(markdown: &str, title: &str, date: &str) -> String {
    if crate::front_matter::split(markdown).is_some() {
        return markdown.to_string();
    }
    format!(
        "---\ntitle: {}\ndate: {date}\n---\n\n{}",
        yaml_scalar(title),
        markdown.trim_start_matches(['\u{feff}', '\n', '\r'])
    )
}

/// 发布到目录：确保目录存在，以 slug 命名并原子写入，返回落盘路径。
pub(crate) fn publish_markdown(markdown: &str, title: &str, dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .map_err(anyhow::Error::from)
        .map_err(|err| err.context(format!("failed to create '{}'", dir.display())))?;
    let path = dir.join(format!("{}.md", slug_for(title)));
    let content = with_front_matter(markdown, title, &crate::date_time::today_utc());
    crate::atomic_file::write_text(&path, &content)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::{publish_markdown, slug_for, with_front_matter};

    #[test]
    fn slug_keeps_words_and_cjk_drops_punctuation() {
        assert_eq!(slug_for("Hello World"), "Hello-World");
        assert_eq!(slug_for("  我的 第一篇：笔记  "), "我的-第一篇笔记");
        assert_eq!(slug_for("a/b\\c.md"), "abcmd");
        assert_eq!(slug_for("---"), "untitled");
        assert_eq!(slug_for(""), "untitled");
        assert_eq!(slug_for(&"长".repeat(200)).chars().count(), 80);
    }

    #[test]
    fn front_matter_is_generated_only_when_missing() {
        let generated = with_front_matter("\n# 正文\n", "标题: 带冒号", "2026-12-22");
        assert_eq!(
            generated,
            "---\ntitle: \"标题: 带冒号\"\ndate: 2026-12-22\n---\n\n# 正文\n"
        );
        let plain = with_front_matter("正文", "simple", "2026-12-22");
        assert!(plain.starts_with("---\ntitle: simple\ndate: 2026-12-22\n---\n\n正文"));

        let existing = "---\ntags: [a]\n---\n\n正文";
        assert_eq!(with_front_matter(existing, "标题", "2026-12-22"), existing);
    }

    #[test]
    fn publish_writes_slugged_file_and_creates_directory() {
        let root = std::env::temp_dir().join(format!("rumark-publish-{}", uuid::Uuid::new_v4()));
        let dir = root.join("posts");
        let path = publish_markdown("# 你好\n", "我的 文章", &dir).expect("发布成功");
        assert_eq!(path, dir.join("我的-文章.md"));
        let text = std::fs::read_to_string(&path).expect("读回文件");
        assert!(text.starts_with("---\ntitle: 我的 文章\ndate: "), "{text}");
        assert!(text.ends_with("# 你好\n"), "{text}");
        let _ = std::fs::remove_dir_all(root);
    }
}
