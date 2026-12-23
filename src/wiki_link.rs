//! 双向链接 `[[页面名]]` 的共享解析与目标匹配（桌面 / Web 共用）。
//!
//! 桌面把 `[[页面名]]` 解析为 [`crate::components::markdown::InlineLink::Wiki`]，
//! Web 则在 Markdown 渲染前把 `[[页面名]]` 改写为 `wiki:` 链接并在序列化时还原；
//! 两端通过本模块的规范化与匹配规则保持同一套链接目标口径。

// Web 改写函数只在 wasm 构建中使用，桌面由单测覆盖。
#![cfg_attr(not(target_family = "wasm"), allow(dead_code))]

/// 双向链接使用的内部协议前缀，区别于普通外部 URL。
pub(crate) const WIKI_LINK_SCHEME: &str = "wiki:";

/// 把页面名包装成内部链接目标。
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) fn wiki_open_target(target: &str) -> String {
    format!("{WIKI_LINK_SCHEME}{target}")
}

/// 从内部链接目标还原页面名。
pub(crate) fn wiki_target_from_open_target(open_target: &str) -> Option<&str> {
    open_target.strip_prefix(WIKI_LINK_SCHEME)
}

/// 拆分 `文档#片段`（块引用语法）：返回（文档部分, 可选的片段）。
///
/// `#` 之后为空时视为没有片段，整串按文档名处理。
pub(crate) fn split_wiki_target(raw: &str) -> (&str, Option<&str>) {
    match raw.split_once('#') {
        Some((document, fragment)) if !fragment.trim().is_empty() => {
            (document, Some(fragment.trim()))
        }
        _ => (raw, None),
    }
}

/// 规范化 `[[目标]]`：去首尾空白、统一路径分隔符、去掉前导 `./`、`../` 与 `.md` 后缀，转小写供比较。
pub(crate) fn normalize_wiki_target(raw: &str) -> String {
    let mut target = raw.trim().replace('\\', "/");
    loop {
        if let Some(rest) = target.strip_prefix("./") {
            target = rest.to_string();
        } else if let Some(rest) = target.strip_prefix("../") {
            target = rest.to_string();
        } else {
            break;
        }
    }
    target = target.trim_start_matches('/').to_string();
    let lower = target.to_ascii_lowercase();
    for suffix in [".markdown", ".md"] {
        if let Some(stem) = lower.strip_suffix(suffix)
            && !stem.is_empty()
        {
            target = target[..stem.len()].to_string();
            break;
        }
    }
    target.to_lowercase()
}

/// 计算规范化后的链接目标与候选文档路径的匹配分数（越小越优，`None` 为不匹配）。
///
/// 0：文件名主干完全匹配；1：带目录的相对路径后缀（或完整路径）匹配。
pub(crate) fn wiki_match_score(normalized_target: &str, candidate: &str) -> Option<u8> {
    if normalized_target.is_empty() {
        return None;
    }
    let normalized_candidate = candidate.replace('\\', "/");
    let normalized_candidate = normalized_candidate.trim_start_matches('/');
    let lower = normalized_candidate.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('/')
        .map_or(lower.as_str(), |(_, name)| name)
        .strip_suffix(".md")
        .or_else(|| lower.strip_suffix(".markdown"))
        .unwrap_or(&lower);
    if stem == normalized_target {
        return Some(0);
    }
    let without_ext = lower
        .strip_suffix(".md")
        .or_else(|| lower.strip_suffix(".markdown"))
        .unwrap_or(&lower);
    if without_ext == normalized_target || without_ext.ends_with(&format!("/{normalized_target}")) {
        return Some(1);
    }
    None
}

/// 从 Markdown 正文提取简短预览：跳过 Front Matter、空行与分隔线。
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) fn wiki_preview_text(markdown: &str, max_chars: usize) -> String {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = normalized
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .into_iter();
    if lines.next().is_some_and(|line| line == "---") {
        lines = lines
            .skip_while(|line| *line != "---")
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter();
    }
    let mut out = String::new();
    for line in lines.take(3) {
        if line.chars().all(|ch| matches!(ch, '-' | '*' | '_' | ' ')) {
            continue;
        }
        let clean = line.trim_start_matches('#').trim();
        if clean.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(clean);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.chars().take(max_chars).collect()
}

/// 校验 `[[...]]` 内部的页面名是否合法（不含换行、方括号等破坏结构的内容）。
pub(crate) fn is_valid_wiki_target(target: &str) -> bool {
    !target.trim().is_empty()
        && target.len() <= 200
        && !target
            .chars()
            .any(|ch| matches!(ch, '[' | ']' | '\n' | '\r' | '\0') || ch.is_control())
}

/// 把页面名编码成适合 Markdown 链接目标的字符串（Web 渲染前改写用）。
pub(crate) fn escape_wiki_dest(target: &str) -> String {
    let mut out = String::with_capacity(target.len());
    for ch in target.chars() {
        match ch {
            '%' | ' ' | '(' | ')' | '<' | '>' | '\\' | '"' => {
                out.push_str(&format!("%{:02X}", ch as u32));
            }
            _ => out.push(ch),
        }
    }
    out
}

/// 还原 `escape_wiki_dest` 编码的页面名。
pub(crate) fn unescape_wiki_dest(dest: &str) -> String {
    let bytes = dest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Some(high) = (bytes[index + 1] as char).to_digit(16)
            && let Some(low) = (bytes[index + 2] as char).to_digit(16)
        {
            out.push((high * 16 + low) as u8);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 把 Web 端 Markdown 中的 `[[页面名]]` 改写为 `[页面名](wiki:...)`。
///
/// 保守跳过围栏代码块、行内代码、已有链接、图片与自动链接，避免破坏原有 Markdown 语法；
/// `to_markdown` 再依据 `data-wiki` 属性还原成 `[[页面名]]`。
pub(crate) fn rewrite_wiki_links_for_web(markdown: &str) -> String {
    let bytes = markdown.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut index = 0usize;
    let mut fence: Option<(u8, usize)> = None;

    while index < len {
        if let Some((marker, count)) = fence {
            let line_end = markdown[index..]
                .find('\n')
                .map_or(len, |offset| index + offset + 1);
            let line = &markdown[index..line_end];
            out.push_str(line);
            let trimmed = line.trim_start();
            let leading = line.len() - trimmed.len();
            if leading < 4 && trimmed.bytes().take_while(|byte| *byte == marker).count() >= count {
                fence = None;
            }
            index = line_end;
            continue;
        }

        if bytes[index] == b'`' {
            let run = bytes[index..]
                .iter()
                .take_while(|byte| **byte == b'`')
                .count();
            if run >= 3 {
                fence = Some((b'`', run));
                out.push_str(&markdown[index..index + run]);
                index += run;
                continue;
            }
            let closing = markdown[index + run..].find(&"`".repeat(run));
            if let Some(offset) = closing {
                let end = index + run + offset + run;
                out.push_str(&markdown[index..end]);
                index = end;
                continue;
            }
        }

        if bytes[index] == b'~' {
            let run = bytes[index..]
                .iter()
                .take_while(|byte| **byte == b'~')
                .count();
            if run >= 3 {
                fence = Some((b'~', run));
                out.push_str(&markdown[index..index + run]);
                index += run;
                continue;
            }
        }

        // 双向链接先于普通链接判断：`[[页面名]]` 否则会被当成 `[...]` 链接结构整段跳过。
        if bytes[index] == b'['
            && bytes.get(index + 1) == Some(&b'[')
            && (index == 0 || bytes[index - 1] != b'!')
            && let Some(close) = markdown[index + 2..].find("]]")
        {
            let target = &markdown[index + 2..index + 2 + close];
            if is_valid_wiki_target(target) {
                let end = index + 2 + close + 2;
                out.push('[');
                out.push_str(target);
                out.push_str("](wiki:");
                out.push_str(&escape_wiki_dest(target));
                out.push(')');
                index = end;
                continue;
            }
        }

        // 已有 `[...](...)` / `![...]` 与 `<...>` 自动链接原样跳过，避免二次包装。
        if bytes[index] == b'[' || (bytes[index] == b'!' && bytes.get(index + 1) == Some(&b'[')) {
            let start = index + usize::from(bytes[index] == b'!');
            let closing_end = scan_bracket_target(markdown, start);
            out.push_str(&markdown[index..closing_end]);
            index = closing_end;
            continue;
        }

        if bytes[index] == b'<'
            && let Some(end) = markdown[index + 1..].find('>')
        {
            let end = index + 1 + end + 1;
            out.push_str(&markdown[index..end]);
            index = end;
            continue;
        }

        let ch = markdown[index..]
            .chars()
            .next()
            .expect("索引在字符串范围内");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// 扫描 `[...](...)` 或 `[...][...]` 等已有链接结构，返回闭合末端。
fn scan_bracket_target(markdown: &str, start: usize) -> usize {
    let Some(close) = markdown[start + 1..].find(']') else {
        return start + 1;
    };
    let label_end = start + 1 + close;
    let Some(after) = markdown.get(label_end + 1..) else {
        return label_end + 1;
    };
    if after.starts_with('(') {
        return after
            .find(')')
            .map_or(label_end + 1, |dest_close| label_end + 1 + dest_close + 1);
    }
    if after.starts_with('[') {
        return after
            .find(']')
            .map_or(label_end + 1, |ref_close| label_end + 1 + ref_close + 1);
    }
    label_end + 1
}

#[cfg(not(target_family = "wasm"))]
mod native {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::Instant;

    use super::{normalize_wiki_target, wiki_match_score, wiki_preview_text};

    const MAX_SCAN_ENTRIES: usize = 2000;
    const MAX_SCAN_DEPTH: usize = 12;
    const CACHE_TTL_SECS: u64 = 3;

    /// 已解析文档的路径与预览内容。
    #[derive(Clone, Debug)]
    pub(crate) struct WikiLinkEntry {
        pub(crate) path: PathBuf,
        pub(crate) preview: String,
    }

    #[derive(Default)]
    struct CacheState {
        scanned_at: Option<Instant>,
        entries: HashMap<(PathBuf, String), Option<WikiLinkEntry>>,
    }

    /// 工作区双向链接解析缓存：目录扫描与预览读取有短时 TTL，避免渲染每帧重复读盘。
    #[derive(Default)]
    pub(crate) struct WikiLinkCache {
        state: Mutex<CacheState>,
    }

    impl rgpui::Global for WikiLinkCache {}

    impl WikiLinkCache {
        /// 按顺序在候选根目录中查找页面名对应的文档（`文档#片段` 只按文档部分匹配）。
        pub(crate) fn resolve(&self, roots: &[PathBuf], target: &str) -> Option<WikiLinkEntry> {
            let (document, _fragment) = super::split_wiki_target(target);
            let normalized = normalize_wiki_target(document);
            if normalized.is_empty() {
                return None;
            }
            let mut state = self.state.lock().expect("缓存锁不应被毒化");
            let expired = state
                .scanned_at
                .is_none_or(|at| at.elapsed().as_secs() >= CACHE_TTL_SECS);
            if expired {
                state.entries.clear();
                state.scanned_at = Some(Instant::now());
            }
            for root in roots {
                let key = (root.clone(), normalized.clone());
                let entry = state
                    .entries
                    .entry(key)
                    .or_insert_with(|| find_wiki_document(root, &normalized))
                    .clone();
                if entry.is_some() {
                    return entry;
                }
            }
            None
        }

        /// 文档保存 / 载入后主动让预览缓存失效，避免悬停显示旧内容。
        pub(crate) fn invalidate(&self) {
            let mut state = self.state.lock().expect("缓存锁不应被毒化");
            state.entries.clear();
            state.scanned_at = None;
        }
    }

    /// 在单个根目录内按匹配分数查找最合适的 Markdown 文件，并读取简短预览。
    fn find_wiki_document(root: &Path, normalized: &str) -> Option<WikiLinkEntry> {
        if !root.is_dir() {
            return None;
        }
        let mut best: Option<(u8, PathBuf)> = None;
        let mut visited = 0usize;
        let walker = ignore::WalkBuilder::new(root)
            .hidden(false)
            .git_ignore(true)
            .max_depth(Some(MAX_SCAN_DEPTH))
            .build();
        for entry in walker {
            if visited >= MAX_SCAN_ENTRIES {
                break;
            }
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            if !path.is_file()
                || !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                continue;
            }
            visited += 1;
            let candidate = path.to_string_lossy();
            if let Some(score) = wiki_match_score(normalized, &candidate)
                && best.as_ref().is_none_or(|(current, _)| score < *current)
            {
                best = Some((score, path.to_path_buf()));
            }
        }
        let (_, path) = best?;
        let bytes = std::fs::read(&path).ok()?;
        let bytes = &bytes[..bytes.len().min(4096)];
        let text = String::from_utf8_lossy(bytes);
        let preview = wiki_preview_text(&text, 120);
        Some(WikiLinkEntry { path, preview })
    }
}

#[cfg(not(target_family = "wasm"))]
pub(crate) use native::WikiLinkCache;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_document_and_fragment() {
        assert_eq!(split_wiki_target("笔记#小节 A"), ("笔记", Some("小节 A")));
        assert_eq!(split_wiki_target(" 笔记.md "), (" 笔记.md ", None));
        assert_eq!(split_wiki_target("笔记#"), ("笔记#", None));
        // 只有片段：文档部分为空，调用方按「当前文档」处理。
        assert_eq!(split_wiki_target("#只有片段"), ("", Some("只有片段")));
    }

    #[test]
    fn normalizes_wiki_targets_consistently() {
        assert_eq!(normalize_wiki_target("  笔记.md  "), "笔记");
        assert_eq!(normalize_wiki_target("./docs/笔记.MD"), "docs/笔记");
        assert_eq!(normalize_wiki_target("..\\docs\\笔记"), "docs/笔记");
        assert_eq!(normalize_wiki_target("/README.markdown"), "readme");
    }

    #[test]
    fn scores_stem_and_relative_path_matches() {
        assert_eq!(wiki_match_score("笔记", "D:/docs/笔记.md"), Some(0));
        assert_eq!(wiki_match_score("docs/笔记", "D:/docs/笔记.md"), Some(1));
        assert_eq!(wiki_match_score("d:/docs/笔记", "D:/docs/笔记.md"), Some(1));
        assert_eq!(wiki_match_score("其它", "D:/docs/笔记.md"), None);
        assert_eq!(wiki_match_score("", "D:/docs/笔记.md"), None);
    }

    #[test]
    fn rewrites_only_real_wiki_links() {
        let markdown = "# [[首页]]\n\n`[[代码]]`\n\n```\n[[围栏]]\n```\n\n[普通](https://x.com) 与 ![[图片]] 和 [[带空格的 页面]]\n";
        let rewritten = rewrite_wiki_links_for_web(markdown);
        assert!(rewritten.contains("# [首页](wiki:首页)\n"), "{rewritten}");
        assert!(rewritten.contains("`[[代码]]`"), "{rewritten}");
        assert!(rewritten.contains("```\n[[围栏]]\n```"), "{rewritten}");
        assert!(rewritten.contains("[普通](https://x.com)"), "{rewritten}");
        assert!(rewritten.contains("![[图片]]"), "{rewritten}");
        assert!(
            rewritten.contains("[带空格的 页面](wiki:带空格的%20页面)"),
            "{rewritten}"
        );
        assert_eq!(unescape_wiki_dest("a%20b%28c%29%25"), "a b(c)%");
    }

    #[test]
    fn extracts_preview_skipping_front_matter_and_rules() {
        let md = "---\ntitle: 跳过\n---\n\n# 标题一\n\n正文内容\n\n---\n\n后续内容\n";
        assert_eq!(wiki_preview_text(md, 100), "标题一 正文内容");
    }
}
