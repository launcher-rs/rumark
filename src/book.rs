//! 书籍导出：识别 mdbook 风格的目录并汇总章节。
//!
//! 目录里有 `book.toml` 就视为一本书：标题取 `[book] title`，章节顺序取
//! `src/SUMMARY.md` 的链接；没有 SUMMARY 时退回 `src` 下全部 Markdown。
//! 汇总后的正文沿用现有导出管线（PDF / DOCX / EPUB 都可用）。

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// 书籍配置文件（与 mdbook 兼容）。
pub(crate) const BOOK_CONFIG_FILE: &str = "book.toml";

/// 书籍清单：标题与按顺序排列的章节文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BookManifest {
    pub(crate) title: String,
    pub(crate) chapters: Vec<PathBuf>,
}

/// 读取书籍清单：标题取 book.toml，章节取 src/SUMMARY.md 的链接，缺失时退回全部 md。
pub(crate) fn load_book(dir: &Path) -> Result<BookManifest> {
    let config = std::fs::read_to_string(dir.join(BOOK_CONFIG_FILE)).unwrap_or_default();
    let title = book_title(&config).unwrap_or_else(|| {
        dir.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "Untitled Book".to_string())
    });
    let source_dir = dir.join("src");
    let mut chapters = Vec::new();
    if let Ok(summary) = std::fs::read_to_string(source_dir.join("SUMMARY.md")) {
        for chapter in chapters_from_summary(&summary) {
            let path = source_dir.join(chapter);
            if path.is_file() {
                chapters.push(path);
            }
        }
    }
    if chapters.is_empty() {
        chapters = markdown_files_in(&source_dir)?;
    }
    anyhow::ensure!(!chapters.is_empty(), "书中没有找到 Markdown 章节");
    Ok(BookManifest { title, chapters })
}

/// 从 book.toml 中取 `[book] title`。
pub(crate) fn book_title(config: &str) -> Option<String> {
    let value: toml::Value = toml::from_str(config).ok()?;
    value
        .get("book")?
        .get("title")?
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
}

/// 从 SUMMARY.md 中提取章节相对路径（跳过外链、锚点与非 Markdown 目标）。
pub(crate) fn chapters_from_summary(summary: &str) -> Vec<String> {
    let mut chapters = Vec::new();
    for line in summary.lines() {
        let line = line.trim();
        // 形如 `- [第一章](chapter_1.md)`：只取链接目标。
        let Some(open) = line.find("](") else {
            continue;
        };
        let rest = &line[open + 2..];
        let Some(close) = rest.find(')') else {
            continue;
        };
        let target = rest[..close].trim();
        let target = target.split('#').next().unwrap_or("").trim();
        let lower = target.to_ascii_lowercase();
        if target.is_empty()
            || lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
            || !lower.ends_with(".md")
        {
            continue;
        }
        chapters.push(target.to_string());
    }
    chapters
}

/// src 目录下全部 Markdown 文件（按路径排序，排除 SUMMARY）。
fn markdown_files_in(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_markdown(dir, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_markdown(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", dir.display()));
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_markdown(&path, out)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            && path.file_name().is_none_or(|name| name != "SUMMARY.md")
        {
            out.push(path);
        }
    }
    Ok(())
}

/// 汇总书籍正文：章节按顺序拼接，缺标题的章节自动补一级标题。
pub(crate) fn book_markdown(manifest: &BookManifest) -> Result<String> {
    let mut out = String::new();
    for chapter in &manifest.chapters {
        let text = crate::editor::read_markdown_file(chapter)
            .with_context(|| format!("failed to read '{}'", chapter.display()))?;
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if !text.starts_with('#') {
            let title = chapter
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_default();
            out.push_str(&format!("# {title}\n\n"));
        }
        out.push_str(text);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{book_markdown, book_title, chapters_from_summary, load_book};

    #[test]
    fn reads_title_from_book_config() {
        assert_eq!(
            book_title("[book]\ntitle = \" 我的书 \"\n"),
            Some("我的书".to_string())
        );
        assert_eq!(book_title("[book]\nauthors = [\"x\"]\n"), None);
        assert_eq!(book_title("not toml"), None);
    }

    #[test]
    fn extracts_chapters_from_summary() {
        let summary = "# Summary\n\n- [前言](intro.md)\n- [第一章](chapter_1.md#section)\n  - [子节](./deep/child.md)\n- [外链](https://example.com/a.md)\n- [非 Markdown](notes.txt)\n";
        assert_eq!(
            chapters_from_summary(summary),
            vec![
                "intro.md".to_string(),
                "chapter_1.md".to_string(),
                "./deep/child.md".to_string(),
            ]
        );
    }

    #[test]
    fn loads_book_from_directory_and_concatenates_chapters() {
        let root = std::env::temp_dir().join(format!("rumark-book-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("src/deep")).expect("create dirs");
        std::fs::write(root.join("book.toml"), "[book]\ntitle = \"测试书\"\n")
            .expect("write config");
        std::fs::write(
            root.join("src/SUMMARY.md"),
            "- [一](one.md)\n- [二](two.md)\n- [深](deep/three.md)\n",
        )
        .expect("write summary");
        std::fs::write(root.join("src/one.md"), "# 第一章\n\n内容一\n").expect("write one");
        std::fs::write(root.join("src/two.md"), "没有标题的内容二\n").expect("write two");
        std::fs::write(root.join("src/deep/three.md"), "# 第三章\n").expect("write three");

        let manifest = load_book(&root).expect("加载书籍");
        assert_eq!(manifest.title, "测试书");
        assert_eq!(manifest.chapters.len(), 3);
        let markdown = book_markdown(&manifest).expect("汇总正文");
        assert!(markdown.contains("# 第一章"));
        // 缺标题的章节补一级标题（文件名）。
        assert!(markdown.contains("# two\n\n没有标题的内容二"), "{markdown}");
        assert!(markdown.contains("# 第三章"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn falls_back_to_all_markdown_when_summary_missing() {
        let root = std::env::temp_dir().join(format!("rumark-book-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("src")).expect("create dirs");
        std::fs::write(root.join("book.toml"), "[book]\n").expect("write config");
        std::fs::write(root.join("src/b.md"), "# B\n").expect("write b");
        std::fs::write(root.join("src/a.md"), "# A\n").expect("write a");
        std::fs::write(root.join("src/SUMMARY.md"), "# Summary\n").expect("write summary");
        let manifest = load_book(&root).expect("加载书籍");
        // 标题缺省用目录名。
        assert_eq!(
            manifest.title,
            root.file_name().unwrap().to_string_lossy().to_string()
        );
        let names: Vec<String> = manifest
            .chapters
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["a.md", "b.md"]);
        let _ = std::fs::remove_dir_all(root);
    }
}
