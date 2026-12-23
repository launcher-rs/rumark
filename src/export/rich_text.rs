//! 面向内容平台的一键复制排版：Markdown → 带 inline style 的 HTML 片段。
//!
//! 公众号 / 知乎等平台编辑器会剥掉 `<style>` 标签与 class，只保留元素的
//! `style` 属性，因此这里**不生成完整文档、不使用样式表**，渲染时直接把
//! 样式写到每个标签上。样式刻意保守：系统字体栈、有限的颜色与间距，
//! 保证粘贴到各平台后不需要再调整。
//!
//! 平台差异集中在 [`RichPlatform`]：通用输出标准内联样式；公众号额外处理
//! 代码块空白、列表 section 包裹与嵌套列表扁平化（否则微信会多加项目符号）；
//! 知乎把公式转成 `data-eeimg` 图片；今日头条把公式转成 SVG 图片（头条服务端
//! 渲染不认公式源码，只接受图片，与文颜 toutiao 平台一致）。图片沿用现有 data
//! URI 内嵌，Mermaid 在启用 `mermaid-render` 时转 SVG 图片，否则回退等宽源码。

use std::path::Path;

#[cfg(not(target_family = "wasm"))]
use base64::Engine as _;
#[cfg(not(target_family = "wasm"))]
use rgpui::rgba;

use super::{Align, Block, Inline, ListItem, parse_blocks};

/// 转义 HTML 特殊字符。这里自带实现，避免依赖桌面专属的 `components` 模块
/// （Web 目标不编译它），保证富文本排版在两端使用同一份逻辑。
fn escape_html_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// 原始 HTML 块在富文本复制里按文本转义展示：平台编辑器对未知标签的清洗策略
/// 各不相同，保守转义比放行标签更安全，也不会把脚本带进目标平台。
fn sanitize_html_fragment(raw: &str) -> String {
    escape_html_text(raw)
}

/// 一键复制的目标平台。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RichPlatform {
    /// 通用内联样式，适合掘金 / CSDN / 博客后台等兼容标准 HTML 的编辑器。
    Generic,
    /// 微信公众号：列表与代码块需要针对微信编辑器做后处理。
    Wechat,
    /// 知乎：公式使用知乎专有的 `data-eeimg` 图片格式。
    Zhihu,
    /// 今日头条：公式渲染为 SVG 图片（头条服务端渲染不认公式源码）。
    Toutiao,
}

impl RichPlatform {
    /// 菜单与下拉框用的稳定标识，便于持久化用户选择（Web 端使用）。
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Wechat => "wechat",
            Self::Zhihu => "zhihu",
            Self::Toutiao => "toutiao",
        }
    }

    /// 从稳定标识还原平台，未知值回退通用（Web 端使用）。
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    pub(crate) fn parse(value: &str) -> Self {
        match value {
            "wechat" => Self::Wechat,
            "zhihu" => Self::Zhihu,
            "toutiao" => Self::Toutiao,
            _ => Self::Generic,
        }
    }
}

const ROOT_STYLE: &str =
    "font-size:16px;line-height:1.75;word-wrap:break-word;letter-spacing:.2px;";
const H1: &str = "font-size:24px;font-weight:bold;line-height:1.4;margin:1.2em 0 .6em;";
const H2: &str = "font-size:20px;font-weight:bold;line-height:1.4;margin:1.1em 0 .5em;";
const H3: &str = "font-size:18px;font-weight:bold;line-height:1.4;margin:1em 0 .5em;";
const H4: &str = "font-size:16px;font-weight:bold;line-height:1.4;margin:1em 0 .5em;";
const P: &str = "margin:0 0 1em;";
const STRONG: &str = "font-weight:bold;";
const EM: &str = "font-style:italic;";
const DEL: &str = "text-decoration:line-through;";
const INLINE_CODE: &str = "font-family:Consolas,Monaco,monospace;font-size:14px;\
     background-color:#f6f8fa;color:#c7254e;padding:2px 5px;border-radius:3px;";
const PRE: &str = "background-color:#f6f8fa;padding:12px 16px;border-radius:4px;\
     overflow:auto;margin:0 0 1em;font-size:14px;line-height:1.6;";
const PRE_CODE: &str = "font-family:Consolas,Monaco,monospace;font-size:14px;background-color:transparent;\
     color:#24292f;padding:0;";
const QUOTE: &str = "border-left:4px solid #d0d7de;margin:0 0 1em;padding:8px 16px;\
     color:#57606a;background-color:#f6f8fa;";
const LIST: &str = "margin:0 0 1em;padding-left:2em;";
const LI: &str = "margin:.25em 0;";
const TABLE: &str = "border-collapse:collapse;width:100%;margin:0 0 1em;font-size:14px;";
const TH: &str = "border:1px solid #d0d7de;padding:6px 12px;background-color:#f6f8fa;\
     font-weight:bold;";
const TD: &str = "border:1px solid #d0d7de;padding:6px 12px;";
const IMG: &str = "max-width:100%;height:auto;display:block;margin:1em auto;";
const HR: &str = "border:none;border-top:1px solid #d0d7de;margin:2em 0;";
const LINK: &str = "color:#0969da;text-decoration:none;";
const FOOTNOTE: &str = "font-size:12px;color:#57606a;vertical-align:super;";
const MATH_FALLBACK: &str = "font-family:Consolas,Monaco,monospace;font-size:14px;\
     background-color:#f6f8fa;padding:2px 5px;border-radius:3px;";
const ZHIHU_MATH: &str = "margin:0 auto;width:auto;max-width:100%;display:block;";
/// 头条公式图片：行内垂直居中，跟随文字行高。
const TOUTIAO_MATH: &str = "vertical-align:middle;max-width:100%;height:auto;";

/// 把 Markdown 渲染为可直接写入剪贴板 `text/html` 的片段。
///
/// 返回的是**片段**而非完整文档：外层包 `<section>` 承载根样式，调用方不需要
/// 再补 `<html>/<head>`，粘贴到平台编辑器时也不会带进页面级标签。
pub(crate) fn render_rich_html(
    markdown: &str,
    platform: RichPlatform,
    #[cfg_attr(target_family = "wasm", allow(unused_variables))] base_dir: Option<&Path>,
) -> String {
    let blocks = parse_blocks(markdown);
    let mut ctx = RenderCtx {
        platform,
        base_dir,
        list_depth: 0,
        out: String::new(),
    };
    let color = if platform == RichPlatform::Wechat {
        "#000"
    } else {
        "#24292f"
    };
    ctx.out
        .push_str(&format!("<section style=\"{ROOT_STYLE}color:{color};\">"));
    ctx.render_blocks(&blocks);
    ctx.out.push_str("</section>");
    ctx.out
}

struct RenderCtx<'a> {
    platform: RichPlatform,
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    base_dir: Option<&'a Path>,
    /// 列表嵌套深度；公众号在深度大于 1 时把嵌套列表扁平化为 section。
    list_depth: usize,
    out: String,
}

impl RenderCtx<'_> {
    fn render_blocks(&mut self, blocks: &[Block]) {
        for block in blocks {
            self.render_block(block);
        }
    }

    fn render_block(&mut self, block: &Block) {
        match block {
            Block::Heading { level, inline } => {
                let style = match level {
                    1 => H1,
                    2 => H2,
                    3 => H3,
                    _ => H4,
                };
                self.out.push_str(&format!("<h{level} style=\"{style}\">"));
                self.render_inline(inline);
                self.out.push_str(&format!("</h{level}>"));
            }
            Block::Paragraph(inline) => {
                if inline.is_empty() {
                    return;
                }
                self.out.push_str(&format!("<p style=\"{P}\">"));
                self.render_inline(inline);
                self.out.push_str("</p>");
            }
            Block::PageBreak => self.out.push_str("<hr/>"),
            Block::Code { lang: _, code } => self.render_code(code),
            Block::Mermaid(code) => self.render_mermaid(code),
            Block::Math(code) => self.render_math(code),
            Block::Quote(inner) => {
                self.out
                    .push_str(&format!("<blockquote style=\"{QUOTE}\">"));
                self.render_blocks(inner);
                self.out.push_str("</blockquote>");
            }
            Block::List {
                ordered,
                start,
                items,
            } => self.render_list(*ordered, *start, items),
            Block::Table {
                headers,
                aligns,
                rows,
            } => self.render_table(headers, aligns, rows),
            Block::Rule => self.out.push_str(&format!("<hr style=\"{HR}\">")),
            Block::Html(raw) => self.out.push_str(&sanitize_html_fragment(raw)),
        }
    }

    fn render_inline(&mut self, inline: &[Inline]) {
        for node in inline {
            match node {
                Inline::Text(text) => self.out.push_str(&escape_html_text(text)),
                Inline::Strong(inner) => self.wrap_inline("strong", STRONG, inner),
                Inline::Emphasis(inner) => self.wrap_inline("em", EM, inner),
                Inline::Strike(inner) => self.wrap_inline("del", DEL, inner),
                Inline::Code(code) => {
                    self.out
                        .push_str(&format!("<code style=\"{INLINE_CODE}\">"));
                    self.out.push_str(&escape_html_text(code));
                    self.out.push_str("</code>");
                }
                Inline::Math(code) => self.render_math(code),
                Inline::Link { label, url } => {
                    self.out.push_str(&format!(
                        "<a href=\"{}\" style=\"{LINK}\">{}</a>",
                        escape_html_text(url),
                        escape_html_text(label)
                    ));
                }
                Inline::Image { alt, url } => self.render_image(alt, url),
                Inline::FootnoteRef(label) => {
                    self.out.push_str(&format!(
                        "<sup style=\"{FOOTNOTE}\">[{}]</sup>",
                        escape_html_text(label)
                    ));
                }
                Inline::Break => self.out.push_str("<br>"),
            }
        }
    }

    fn wrap_inline(&mut self, tag: &str, style: &str, inner: &[Inline]) {
        self.out.push_str(&format!("<{tag} style=\"{style}\">"));
        self.render_inline(inner);
        self.out.push_str(&format!("</{tag}>"));
    }

    fn render_code(&mut self, code: &str) {
        let escaped = escape_html_text(code);
        // 微信编辑器会吞掉代码块里的换行和连续空格，显式转成 <br> 与 &nbsp;。
        let body = if self.platform == RichPlatform::Wechat {
            escaped
                .replace('\n', "<br>")
                .replace(' ', "&nbsp;")
                .replace('\t', "&nbsp;&nbsp;&nbsp;&nbsp;")
        } else {
            escaped
        };
        self.out.push_str(&format!(
            "<pre style=\"{PRE}\"><code style=\"{PRE_CODE}\">{body}</code></pre>"
        ));
    }

    fn render_mermaid(&mut self, code: &str) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(svg) = super::mermaid::render_svg(code) {
            let uri = super::mermaid::svg_data_uri(&svg);
            self.out.push_str(&format!(
                "<img src=\"{}\" alt=\"Mermaid\" style=\"{IMG}\">",
                escape_html_text(&uri)
            ));
            return;
        }
        // Web 目标不链接 Mermaid 渲染器（懒加载 chunk 独立），以及渲染失败时，
        // 都保持源码可读，不让内容丢失。
        self.render_code(code);
    }

    fn render_math(&mut self, code: &str) {
        match self.platform {
            RichPlatform::Zhihu => {
                // 知乎编辑器只认 data-eeimg 图片，alt 里保留公式源码供二次编辑。
                self.out.push_str(&format!(
                    "<img data-eeimg=\"true\" alt=\"{}\" style=\"{ZHIHU_MATH}\">",
                    escape_html_text(code)
                ));
            }
            RichPlatform::Toutiao => {
                // 头条服务端渲染不认公式源码，必须转成 SVG 图片；alt 保留源码。
                // Web 端不链接 ratex 排版栈，回退为等宽源码，保证内容不丢。
                #[cfg(not(target_family = "wasm"))]
                if let Some(uri) = toutiao_math_data_uri(code) {
                    self.out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\" style=\"{TOUTIAO_MATH}\">",
                        escape_html_text(&uri),
                        escape_html_text(code)
                    ));
                    return;
                }
                self.out.push_str(&format!(
                    "<code style=\"{MATH_FALLBACK}\">{}</code>",
                    escape_html_text(code)
                ));
            }
            _ => {
                self.out.push_str(&format!(
                    "<code style=\"{MATH_FALLBACK}\">{}</code>",
                    escape_html_text(code)
                ));
            }
        }
    }

    fn render_image(&mut self, alt: &str, url: &str) {
        let src = self.resolve_image_src(url);
        self.out.push_str(&format!(
            "<img src=\"{}\" alt=\"{}\" style=\"{IMG}\">",
            escape_html_text(&src),
            escape_html_text(alt)
        ));
    }

    /// 本地图片转成 data URI；远程与已经是 data URI 的原样保留。
    fn resolve_image_src(&self, url: &str) -> String {
        // Web 目标没有本地文件系统与 base64 依赖，data URI / 远程地址原样透传。
        #[cfg(target_family = "wasm")]
        {
            url.to_string()
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if url.starts_with("data:") || crate::net::is_remote_image_source(url) {
                return url.to_string();
            }
            let Some(bytes) = super::image::load_local_image_bytes(url, self.base_dir) else {
                return url.to_string();
            };
            let path = super::image::resolve_local_path(url, self.base_dir);
            let mime = mime_for_path(&path);
            if mime == "application/octet-stream" {
                return url.to_string();
            }
            format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&bytes)
            )
        }
    }

    fn render_list(&mut self, ordered: bool, start: u64, items: &[ListItem]) {
        self.list_depth += 1;
        // 微信对「ul/ol 直接嵌套在 ul/ol 里」会额外加项目符号，改成带文本标记的 section。
        if self.platform == RichPlatform::Wechat && self.list_depth > 1 {
            for (index, item) in items.iter().enumerate() {
                let marker = if ordered {
                    format!("{}. ", start + index as u64)
                } else {
                    "• ".to_string()
                };
                self.out.push_str("<section style=\"margin-left:1em;\">");
                self.out.push_str(&escape_html_text(&marker));
                self.render_blocks(&item.blocks);
                self.out.push_str("</section>");
            }
            self.list_depth -= 1;
            return;
        }

        let tag = if ordered { "ol" } else { "ul" };
        let start_attr = if ordered && start != 1 {
            format!(" start=\"{start}\"")
        } else {
            String::new()
        };
        self.out
            .push_str(&format!("<{tag}{start_attr} style=\"{LIST}\">"));
        for item in items {
            if self.platform == RichPlatform::Wechat {
                self.out
                    .push_str(&format!("<li style=\"{LI}list-style:none;\"><section>"));
                self.render_blocks(&item.blocks);
                self.out.push_str("</section></li>");
            } else {
                self.out.push_str(&format!("<li style=\"{LI}\">"));
                self.render_blocks(&item.blocks);
                self.out.push_str("</li>");
            }
        }
        self.out.push_str(&format!("</{tag}>"));
        self.list_depth -= 1;
    }

    fn render_table(
        &mut self,
        headers: &[Vec<Inline>],
        aligns: &[Align],
        rows: &[Vec<Vec<Inline>>],
    ) {
        self.out
            .push_str(&format!("<table style=\"{TABLE}\"><thead><tr>"));
        for (index, cell) in headers.iter().enumerate() {
            let align = align_css(aligns.get(index).copied().unwrap_or_default());
            self.out.push_str(&format!("<th style=\"{TH}{align}\">"));
            self.render_inline(cell);
            self.out.push_str("</th>");
        }
        self.out.push_str("</tr></thead><tbody>");
        for row in rows {
            self.out.push_str("<tr>");
            for (index, cell) in row.iter().enumerate() {
                let align = align_css(aligns.get(index).copied().unwrap_or_default());
                self.out.push_str(&format!("<td style=\"{TD}{align}\">"));
                self.render_inline(cell);
                self.out.push_str("</td>");
            }
            self.out.push_str("</tr>");
        }
        self.out.push_str("</tbody></table>");
    }
}

fn align_css(align: Align) -> &'static str {
    match align {
        Align::None => "",
        Align::Left => "text-align:left;",
        Align::Center => "text-align:center;",
        Align::Right => "text-align:right;",
    }
}

/// 把 LaTeX 公式渲染成头条可用的 SVG data URI 图片。
///
/// ratex 排版栈只在桌面端链接（Web 主 wasm 不携带），因此这里按目标分流；
/// 渲染失败（公式语法错误）时返回 `None`，调用方回退为等宽源码，保证内容不丢。
#[cfg(not(target_family = "wasm"))]
fn toutiao_math_data_uri(code: &str) -> Option<String> {
    use rgpui::Hsla;

    let svg =
        crate::components::latex::render_latex_to_svg(code, Hsla::from(rgba(0x24292fff)), 16.0)
            .ok()?;
    if !svg.contains("<svg") {
        return None;
    }
    Some(super::mermaid::svg_data_uri(&svg))
}

#[cfg(not(target_family = "wasm"))]
fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_output_uses_inline_styles_only() {
        let html = render_rich_html("# 标题\n\n**粗体**与`代码`\n", RichPlatform::Generic, None);
        assert!(html.starts_with("<section style="));
        assert!(html.contains("<h1 style="));
        assert!(html.contains("<strong style="));
        assert!(html.contains("<code style="));
        assert!(!html.contains("<style>"), "不应出现样式表: {html}");
        assert!(!html.contains("class="), "不应依赖 class: {html}");
    }

    #[test]
    fn wechat_wraps_list_items_and_flattens_nested_lists() {
        let html = render_rich_html(
            "- 甲\n  - 嵌套一\n  - 嵌套二\n- 乙\n",
            RichPlatform::Wechat,
            None,
        );
        assert!(html.contains("<section>"));
        assert!(html.contains("list-style:none"));
        assert!(html.contains("margin-left:1em"));
        assert!(html.contains("• "), "嵌套列表应带文本标记: {html}");
        assert!(!html.contains("<ul><ul>"), "嵌套 ul 应被扁平化: {html}");
    }

    #[test]
    fn wechat_code_block_uses_br_and_nbsp() {
        let html = render_rich_html("```\na b\n```\n", RichPlatform::Wechat, None);
        assert!(html.contains("<br>"), "换行应转 br: {html}");
        assert!(html.contains("&nbsp;"), "空格应转 nbsp: {html}");
    }

    #[test]
    fn zhihu_math_uses_eeimg_image() {
        let html = render_rich_html("$x^2$", RichPlatform::Zhihu, None);
        assert!(
            html.contains("data-eeimg=\"true\""),
            "公式应转 eeimg: {html}"
        );
        assert!(html.contains("alt=\"x^2\""), "alt 应保留公式源码: {html}");
    }

    #[test]
    fn toutiao_math_renders_as_image_or_source_fallback() {
        let html = render_rich_html("$x^2$", RichPlatform::Toutiao, None);
        // 桌面端 ratex 可用时为 SVG 图片，Web 端回退等宽源码；两种都保留公式内容。
        #[cfg(not(target_family = "wasm"))]
        assert!(
            html.contains("data:image/svg+xml"),
            "桌面端头条公式应转 SVG 图片: {html}"
        );
        #[cfg(target_family = "wasm")]
        assert!(html.contains("x^2"), "Web 端回退源码: {html}");
        assert!(html.contains("x^2"), "alt 或源码应保留公式: {html}");
    }

    #[test]
    fn platform_roundtrip_is_stable() {
        for platform in [
            RichPlatform::Generic,
            RichPlatform::Wechat,
            RichPlatform::Zhihu,
            RichPlatform::Toutiao,
        ] {
            assert_eq!(RichPlatform::parse(platform.as_str()), platform);
        }
        assert_eq!(RichPlatform::parse("unknown"), RichPlatform::Generic);
        assert_eq!(RichPlatform::parse("toutiao"), RichPlatform::Toutiao);
    }

    #[test]
    fn table_and_quote_render_with_inline_styles() {
        let html = render_rich_html(
            "> 引用\n\n| 甲 | 乙 |\n| --- | ---: |\n| 1 | 2 |\n",
            RichPlatform::Generic,
            None,
        );
        assert!(html.contains("<blockquote style="));
        assert!(html.contains("<table style="));
        assert!(html.contains("text-align:right;"));
    }
}
