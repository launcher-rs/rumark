//! EPUB 3 导出：纯 Rust 生成（ZIP 容器 + XHTML 章节 + 内嵌图片）。
//!
//! 复用共享块模型（`parse_blocks`）：一级标题切分章节，标题生成 `nav.xhtml` 目录，
//! 本地图片读盘后按原格式放进 `OEBPS/images/` 并把引用改写为相对路径；
//! 远程图片与 `data:` URI 保持原地址，加载失败的图片回退为替代文本。
//! 不引入额外依赖：ZIP 写入用通用依赖 `zip`，时间戳与 UUID 由标准库 / `uuid` 生成。

use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::Path;

use anyhow::{Context as _, Result};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::{Block, ExportOptions, Inline, ListItem, inline_text, parse_blocks};

/// 生成的 EPUB 字节（ZIP 容器，阅读器可直接打开）。
pub(crate) fn render_epub_bytes(markdown: &str, options: &ExportOptions) -> Result<Vec<u8>> {
    let blocks = parse_blocks(markdown);
    let chapters = split_chapters(blocks);
    let language = if markdown.chars().any(crate::text_stats::is_cjk_char) {
        "zh-CN"
    } else {
        "en"
    };

    let mut images = ImageCollector::default();
    let mut headings: Vec<NavEntry> = Vec::new();
    let mut chapter_docs: Vec<(String, String)> = Vec::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let href = format!("text/chapter-{}.xhtml", index + 1);
        let mut renderer = Renderer {
            images: &mut images,
            headings: &mut headings,
            chapter_href: href.clone(),
            next_anchor: 0,
            base_dir: options.base_dir.as_deref(),
        };
        let mut body = String::new();
        renderer.render_blocks(&chapter.blocks, &mut body);
        let title = chapter
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| options.title.clone());
        chapter_docs.push((href, xhtml_document(&title, &body, language)));
    }

    let book_id = format!("urn:uuid:{}", uuid::Uuid::new_v4());
    let modified = utc_timestamp();
    let opf = content_opf(
        options,
        language,
        &book_id,
        &modified,
        &chapter_docs,
        &images.items,
    );
    let nav = nav_xhtml(&headings, language);

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    // EPUB 规范要求 mimetype 是第一个条目且不压缩。
    zip.start_file("mimetype", stored)
        .context("写入 mimetype 失败")?;
    zip.write_all(b"application/epub+zip")
        .context("写入 mimetype 失败")?;
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    write_zip_entry(&mut zip, "META-INF/container.xml", CONTAINER_XML, deflated)?;
    write_zip_entry(&mut zip, "OEBPS/content.opf", &opf, deflated)?;
    write_zip_entry(&mut zip, "OEBPS/nav.xhtml", &nav, deflated)?;
    write_zip_entry(&mut zip, "OEBPS/styles.css", STYLES_CSS, deflated)?;
    for (href, document) in &chapter_docs {
        let path = format!("OEBPS/{href}");
        write_zip_entry(&mut zip, &path, document, deflated)?;
    }
    for image in &images.items {
        let path = format!("OEBPS/{}", image.href);
        zip.start_file(path, deflated).context("写入图片失败")?;
        zip.write_all(&image.bytes).context("写入图片失败")?;
    }
    let cursor = zip.finish().context("结束 ZIP 写入失败")?;
    Ok(cursor.into_inner())
}

fn write_zip_entry(
    zip: &mut ZipWriter<Cursor<Vec<u8>>>,
    path: &str,
    content: &str,
    options: SimpleFileOptions,
) -> Result<()> {
    zip.start_file(path, options)
        .with_context(|| format!("写入 {path} 失败"))?;
    zip.write_all(content.as_bytes())
        .with_context(|| format!("写入 {path} 失败"))?;
    Ok(())
}

/// 一个 EPUB 章节：一级标题处切分。
struct Chapter {
    /// 章节内首个一级标题文本（无则空）。
    title: Option<String>,
    blocks: Vec<Block>,
}

/// 按一级标题切分章节；正文开头的无标题内容单独成章。
fn split_chapters(blocks: Vec<Block>) -> Vec<Chapter> {
    let mut chapters: Vec<Chapter> = Vec::new();
    for block in blocks {
        let heading_title = match &block {
            Block::Heading { level: 1, inline } => Some(inline_text(inline)),
            _ => None,
        };
        if let Some(title) = heading_title {
            chapters.push(Chapter {
                title: Some(title),
                blocks: vec![block],
            });
            continue;
        }
        match chapters.last_mut() {
            Some(chapter) => chapter.blocks.push(block),
            None => chapters.push(Chapter {
                title: None,
                blocks: vec![block],
            }),
        }
    }
    if chapters.is_empty() {
        chapters.push(Chapter {
            title: None,
            blocks: Vec::new(),
        });
    }
    chapters
}

/// 目录条目：标题级别、文本与章节内锚点。
struct NavEntry {
    level: u8,
    text: String,
    href: String,
}

/// 内嵌图片：归档路径、媒体类型与原始字节。
struct EpubImage {
    href: String,
    media_type: &'static str,
    bytes: Vec<u8>,
}

/// 图片收集器：同一来源只嵌入一次，失败的来源记为 `None` 避免重复读盘。
#[derive(Default)]
struct ImageCollector {
    items: Vec<EpubImage>,
    by_source: HashMap<String, Option<String>>,
}

impl ImageCollector {
    fn resolve(&mut self, url: &str, base_dir: Option<&Path>) -> Option<String> {
        if let Some(cached) = self.by_source.get(url) {
            return cached.clone();
        }
        let resolved = self.load(url, base_dir);
        self.by_source.insert(url.to_string(), resolved.clone());
        resolved
    }

    fn load(&mut self, url: &str, base_dir: Option<&Path>) -> Option<String> {
        // 远程地址与内嵌 URI 不落盘：保留原地址交给阅读器处理。
        if url.starts_with("data:") || url.starts_with("http://") || url.starts_with("https://") {
            return None;
        }
        let bytes = super::image::load_local_image_bytes(url, base_dir)?;
        let extension = Path::new(url)
            .extension()
            .map(|ext| ext.to_string_lossy().to_ascii_lowercase())?;
        let (media_type, extension) = match extension.as_str() {
            "png" => ("image/png", "png"),
            "jpg" | "jpeg" => ("image/jpeg", "jpg"),
            "gif" => ("image/gif", "gif"),
            "svg" => ("image/svg+xml", "svg"),
            "webp" => ("image/webp", "webp"),
            "bmp" => ("image/bmp", "bmp"),
            _ => return None,
        };
        let href = format!("images/image-{}.{extension}", self.items.len() + 1);
        self.items.push(EpubImage {
            href: href.clone(),
            media_type,
            bytes,
        });
        Some(href)
    }
}

/// 章节渲染器：给标题编号锚点并记录目录条目。
struct Renderer<'a> {
    images: &'a mut ImageCollector,
    headings: &'a mut Vec<NavEntry>,
    chapter_href: String,
    next_anchor: usize,
    /// 图片相对路径的基准目录（文档所在目录）。
    base_dir: Option<&'a Path>,
}

impl Renderer<'_> {
    fn render_blocks(&mut self, blocks: &[Block], out: &mut String) {
        for block in blocks {
            self.render_block(block, out);
        }
    }

    fn render_block(&mut self, block: &Block, out: &mut String) {
        match block {
            Block::Heading { level, inline } => {
                let level = (*level).clamp(1, 6);
                self.next_anchor += 1;
                let anchor = format!("h-{}", self.next_anchor);
                let text = inline_text(inline);
                self.headings.push(NavEntry {
                    level,
                    text: text.clone(),
                    href: format!("{}#{anchor}", self.chapter_href),
                });
                out.push_str(&format!("<h{level} id=\"{anchor}\">"));
                self.render_inlines(inline, out);
                out.push_str(&format!("</h{level}>\n"));
            }
            Block::Paragraph(inline) => {
                out.push_str("<p>");
                self.render_inlines(inline, out);
                out.push_str("</p>\n");
            }
            Block::Code { lang, code } => {
                out.push_str("<pre><code");
                if let Some(lang) = lang {
                    out.push_str(&format!(" class=\"language-{lang}\""));
                }
                out.push('>');
                out.push_str(&escape_xml(code));
                out.push_str("</code></pre>\n");
            }
            Block::Mermaid(code) => {
                // EPUB 客户端对 SVG 支持不一：与 PDF 失败回退一致，保留等宽源码。
                out.push_str("<pre><code class=\"language-mermaid\">");
                out.push_str(&escape_xml(code));
                out.push_str("</code></pre>\n");
            }
            Block::Math(code) => {
                out.push_str("<pre class=\"math\"><code>");
                out.push_str(&escape_xml(code));
                out.push_str("</code></pre>\n");
            }
            Block::Quote(inner) => {
                out.push_str("<blockquote>\n");
                self.render_blocks(inner, out);
                out.push_str("</blockquote>\n");
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                let tag = if *ordered { "ol" } else { "ul" };
                if *ordered && *start > 1 {
                    out.push_str(&format!("<{tag} start=\"{start}\">\n"));
                } else {
                    out.push_str(&format!("<{tag}>\n"));
                }
                for item in items {
                    self.render_list_item(item, out);
                }
                out.push_str(&format!("</{tag}>\n"));
            }
            Block::Table {
                headers,
                aligns,
                rows,
            } => {
                out.push_str("<table>\n<thead>\n<tr>");
                for (index, cell) in headers.iter().enumerate() {
                    out.push_str("<th");
                    if let Some(align) = aligns.get(index).and_then(align_attr) {
                        out.push_str(&format!(" style=\"text-align: {align}\""));
                    }
                    out.push('>');
                    self.render_inlines(cell, out);
                    out.push_str("</th>");
                }
                out.push_str("</tr>\n</thead>\n<tbody>\n");
                for row in rows {
                    out.push_str("<tr>");
                    for (index, cell) in row.iter().enumerate() {
                        out.push_str("<td");
                        if let Some(align) = aligns.get(index).and_then(align_attr) {
                            out.push_str(&format!(" style=\"text-align: {align}\""));
                        }
                        out.push('>');
                        self.render_inlines(cell, out);
                        out.push_str("</td>");
                    }
                    out.push_str("</tr>\n");
                }
                out.push_str("</tbody>\n</table>\n");
            }
            Block::Rule => out.push_str("<hr/>\n"),
            Block::Html(text) => {
                // 注释不展示；其余 HTML 块按纯文本收纳，避免内容丢失。
                if text.trim_start().starts_with("<!--") {
                    return;
                }
                let plain = strip_html_tags(text);
                if !plain.trim().is_empty() {
                    out.push_str("<p>");
                    out.push_str(&escape_xml(&plain));
                    out.push_str("</p>\n");
                }
            }
        }
    }

    fn render_list_item(&mut self, item: &ListItem, out: &mut String) {
        out.push_str("<li>");
        if let Some(checked) = item.checked {
            out.push_str(if checked { "☑ " } else { "☐ " });
        }
        if item.blocks.len() == 1
            && let Block::Paragraph(inline) = &item.blocks[0]
        {
            self.render_inlines(inline, out);
            out.push_str("</li>\n");
            return;
        }
        out.push('\n');
        self.render_blocks(&item.blocks, out);
        out.push_str("</li>\n");
    }

    fn render_inlines(&mut self, inlines: &[Inline], out: &mut String) {
        for inline in inlines {
            self.render_inline(inline, out);
        }
    }

    fn render_inline(&mut self, inline: &Inline, out: &mut String) {
        match inline {
            Inline::Text(text) => out.push_str(&escape_xml(text)),
            Inline::Strong(inner) => self.render_wrapped(inner, "strong", out),
            Inline::Emphasis(inner) => self.render_wrapped(inner, "em", out),
            Inline::Strike(inner) => self.render_wrapped(inner, "del", out),
            Inline::Code(code) => {
                out.push_str("<code>");
                out.push_str(&escape_xml(code));
                out.push_str("</code>");
            }
            Inline::Math(code) => {
                out.push_str("<span class=\"math\">");
                out.push_str(&escape_xml(code));
                out.push_str("</span>");
            }
            Inline::Link { label, url } => {
                out.push_str("<a href=\"");
                out.push_str(&escape_xml(url));
                out.push_str("\">");
                out.push_str(&escape_xml(label));
                out.push_str("</a>");
            }
            Inline::Image { alt, url } => match self.images.resolve(url, self.base_dir) {
                Some(href) => {
                    out.push_str("<img src=\"");
                    out.push_str(&escape_xml(&href));
                    out.push_str("\" alt=\"");
                    out.push_str(&escape_xml(alt));
                    out.push_str("\"/>");
                }
                None if url.starts_with("data:") || url.starts_with("http") => {
                    out.push_str("<img src=\"");
                    out.push_str(&escape_xml(url));
                    out.push_str("\" alt=\"");
                    out.push_str(&escape_xml(alt));
                    out.push_str("\"/>");
                }
                None => {
                    out.push_str("<span class=\"image-alt\">");
                    out.push_str(&escape_xml(alt));
                    out.push_str("</span>");
                }
            },
            Inline::FootnoteRef(label) => {
                out.push_str("<sup class=\"footnote\">[");
                out.push_str(&escape_xml(label));
                out.push_str("]</sup>");
            }
            Inline::Break => out.push_str("<br/>"),
        }
    }

    fn render_wrapped(&mut self, inner: &[Inline], tag: &str, out: &mut String) {
        out.push_str(&format!("<{tag}>"));
        self.render_inlines(inner, out);
        out.push_str(&format!("</{tag}>"));
    }
}

fn align_attr(align: &super::Align) -> Option<&'static str> {
    match align {
        super::Align::None => None,
        super::Align::Left => Some("left"),
        super::Align::Center => Some("center"),
        super::Align::Right => Some("right"),
    }
}

/// 粗略去掉 HTML 标签，仅保留文本（HTML 块在 EPUB 中按纯文本收纳）。
fn strip_html_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn xhtml_document(title: &str, body: &str, language: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE html>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" lang=\"{language}\" xml:lang=\"{language}\">\n\
<head>\n\
  <meta charset=\"UTF-8\"/>\n\
  <title>{title}</title>\n\
  <link rel=\"stylesheet\" type=\"text/css\" href=\"../styles.css\"/>\n\
</head>\n\
<body>\n{body}</body>\n\
</html>\n",
        title = escape_xml(title)
    )
}

fn nav_xhtml(headings: &[NavEntry], language: &str) -> String {
    // 按标题级别维护嵌套列表：进入更深层时在上一项内开 `<ol>`，回退时先闭 `</ol>` 再闭 `</li>`。
    let mut items = String::new();
    let mut stack: Vec<u8> = Vec::new();
    for entry in headings {
        let level = entry.level.clamp(1, 6);
        while stack.last().is_some_and(|current| *current >= level) {
            items.push_str("</li>\n");
            stack.pop();
            if !stack.is_empty() {
                items.push_str("</ol>\n");
            }
        }
        if !stack.is_empty() {
            items.push_str("<ol>\n");
        }
        items.push_str(&format!(
            "<li><a href=\"{}\">{}</a>",
            escape_xml(&entry.href),
            escape_xml(&entry.text)
        ));
        stack.push(level);
    }
    while !stack.is_empty() {
        items.push_str("</li>\n");
        stack.pop();
        if !stack.is_empty() {
            items.push_str("</ol>\n");
        }
    }
    let nav_items = if headings.is_empty() {
        "<ol>\n<li><a href=\"text/chapter-1.xhtml\">1</a></li>\n</ol>".to_string()
    } else {
        format!("<ol>\n{items}</ol>")
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE html>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{language}\" xml:lang=\"{language}\">\n\
<head><title>目录</title></head>\n\
<body>\n<nav epub:type=\"toc\" id=\"toc\">\n<h1>目录</h1>\n{nav_items}\n</nav>\n</body>\n\
</html>\n"
    )
}

fn content_opf(
    options: &ExportOptions,
    language: &str,
    book_id: &str,
    modified: &str,
    chapters: &[(String, String)],
    images: &[EpubImage],
) -> String {
    let mut manifest = String::from(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n\
    <item id=\"style\" href=\"styles.css\" media-type=\"text/css\"/>\n",
    );
    let mut spine = String::new();
    for (index, (href, _)) in chapters.iter().enumerate() {
        let id = format!("chapter-{}", index + 1);
        manifest.push_str(&format!(
            "    <item id=\"{id}\" href=\"{href}\" media-type=\"application/xhtml+xml\"/>\n"
        ));
        spine.push_str(&format!("    <itemref idref=\"{id}\"/>\n"));
    }
    for (index, image) in images.iter().enumerate() {
        manifest.push_str(&format!(
            "    <item id=\"image-{}\" href=\"{}\" media-type=\"{}\"/>\n",
            index + 1,
            image.href,
            image.media_type
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"book-id\">\n\
  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n\
    <dc:identifier id=\"book-id\">{book_id}</dc:identifier>\n\
    <dc:title>{title}</dc:title>\n\
    <dc:language>{language}</dc:language>\n\
    <dc:creator>rumark</dc:creator>\n\
    <meta property=\"dcterms:modified\">{modified}</meta>\n\
  </metadata>\n\
  <manifest>\n{manifest}  </manifest>\n\
  <spine>\n{spine}  </spine>\n\
</package>\n",
        title = escape_xml(&options.title)
    )
}

const CONTAINER_XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\">\n\
  <rootfiles>\n\
    <rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/>\n\
  </rootfiles>\n\
</container>\n";

const STYLES_CSS: &str =
    "body { margin: 0 4%; line-height: 1.7; font-family: serif; color: #1f2328; }
h1, h2, h3, h4, h5, h6 { line-height: 1.3; margin: 1.2em 0 0.5em; }
h1 { border-bottom: 1px solid #d0d7de; padding-bottom: 0.3em; }
p { margin: 0.6em 0; }
a { color: #0969da; }
blockquote { margin: 0.8em 0; padding: 0.2em 1em; border-left: 3px solid #d0d7de; color: #57606a; }
pre { background: #f6f8fa; padding: 0.8em; overflow-x: auto; border-radius: 6px; }
code { font-family: Consolas, \"Courier New\", monospace; font-size: 0.92em; }
pre code { font-size: 0.88em; }
table { border-collapse: collapse; margin: 0.8em 0; width: 100%; }
th, td { border: 1px solid #d0d7de; padding: 0.35em 0.6em; }
th { background: #f6f8fa; }
hr { border: 0; border-top: 1px solid #d0d7de; margin: 1.2em 0; }
.math { font-family: Georgia, serif; color: #57606a; }
.image-alt { color: #57606a; font-style: italic; }
";

/// 当前 UTC 时间（EPUB3 要求的 `dcterms:modified` 格式）。
fn utc_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// 自 1970-01-01 起的天数转公历日期（Howard Hinnant 的 civil_from_days）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_options() -> ExportOptions {
        ExportOptions {
            title: "测试书".to_string(),
            include_toc: false,
            base_dir: None,
        }
    }

    fn read_entry(bytes: &[u8], name: &str) -> Option<String> {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("合法 zip");
        let mut entry = archive.by_name(name).ok()?;
        let mut content = String::new();
        std::io::Read::read_to_string(&mut entry, &mut content).ok()?;
        Some(content)
    }

    #[test]
    fn epub_container_starts_with_stored_mimetype() {
        let bytes = render_epub_bytes("# 第一章\n\n正文\n", &sample_options()).expect("导出成功");
        assert_eq!(&bytes[..4], b"PK\x03\x04");
        let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).expect("合法 zip");
        let first = archive.by_index(0).expect("首个条目");
        assert_eq!(first.name(), "mimetype");
        assert_eq!(first.compression(), CompressionMethod::Stored);
        drop(first);
        let mimetype = read_entry(&bytes, "mimetype").expect("mimetype 存在");
        assert_eq!(mimetype, "application/epub+zip");
        assert!(read_entry(&bytes, "META-INF/container.xml").is_some());
    }

    #[test]
    fn epub_splits_chapters_and_builds_nav_and_spine() {
        let markdown = "# 第一章\n\n段落 **粗体**\n\n## 小节\n\n- 项目\n\n# 第二章\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n";
        let bytes = render_epub_bytes(markdown, &sample_options()).expect("导出成功");
        let opf = read_entry(&bytes, "OEBPS/content.opf").expect("opf 存在");
        assert!(opf.contains("text/chapter-1.xhtml"));
        assert!(opf.contains("text/chapter-2.xhtml"));
        assert!(opf.contains("<itemref idref=\"chapter-1\"/>"));
        assert!(opf.contains("<itemref idref=\"chapter-2\"/>"));
        assert!(opf.contains("<dc:title>测试书</dc:title>"));
        assert!(opf.contains("dcterms:modified"));

        let first = read_entry(&bytes, "OEBPS/text/chapter-1.xhtml").expect("第一章存在");
        assert!(first.contains("<h1 id=\"h-1\">第一章</h1>"));
        assert!(first.contains("<strong>粗体</strong>"));
        assert!(first.contains("<h2 id=\"h-2\">小节</h2>"));
        assert!(first.contains("<li>项目</li>"));

        let nav = read_entry(&bytes, "OEBPS/nav.xhtml").expect("nav 存在");
        assert!(nav.contains("text/chapter-1.xhtml#h-1"));
        assert!(nav.contains("text/chapter-2.xhtml#h-1"));
        // 二级标题嵌在上一项内：先开 <ol>，回退时先闭 </ol> 再闭 </li>。
        assert!(nav.contains("</a><ol>\n"), "nav: {nav}");
        assert!(nav.contains("</ol>\n</li>\n"), "nav: {nav}");

        let second = read_entry(&bytes, "OEBPS/text/chapter-2.xhtml").expect("第二章存在");
        assert!(second.contains("<table>"));
        assert!(second.contains("<th>A</th>"));
    }

    #[test]
    fn epub_embeds_local_images_and_rewrites_sources() {
        let root = std::env::temp_dir().join(format!("rumark-epub-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        std::fs::write(root.join("pic.png"), b"fake-png-bytes").expect("write image");
        let options = ExportOptions {
            title: "图".to_string(),
            include_toc: false,
            base_dir: Some(root.clone()),
        };
        let bytes = render_epub_bytes("正文 ![示意](pic.png)\n", &options).expect("导出成功");
        let chapter = read_entry(&bytes, "OEBPS/text/chapter-1.xhtml").expect("章节存在");
        assert!(chapter.contains("<img src=\"images/image-1.png\" alt=\"示意\"/>"));
        let opf = read_entry(&bytes, "OEBPS/content.opf").expect("opf 存在");
        assert!(opf.contains("href=\"images/image-1.png\" media-type=\"image/png\""));
        let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).expect("合法 zip");
        let mut image = archive
            .by_name("OEBPS/images/image-1.png")
            .expect("图片存在");
        let mut content = Vec::new();
        std::io::Read::read_to_end(&mut image, &mut content).expect("读图片");
        assert_eq!(content, b"fake-png-bytes");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn civil_dates_cover_epoch_and_leap_years() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
    }
}
