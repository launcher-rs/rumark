//! 面向内容平台的一键复制排版：Markdown → 带 inline style 的 HTML 片段。
//!
//! 公众号 / 知乎等平台编辑器会剥掉 `<style>` 标签与 class，只保留元素的
//! `style` 属性，因此这里**不生成完整文档、不使用样式表**，渲染时直接把
//! 样式写到每个标签上。样式刻意保守：系统字体栈、有限的颜色与间距，
//! 保证粘贴到各平台后不需要再调整。
//!
//! 平台差异集中在 [`RichPlatform`]：通用输出标准内联样式；公众号额外处理
//! 代码块空白、列表 section 包裹与嵌套列表扁平化（否则微信会多加项目符号）；
//! 知乎把公式转成 `data-eeimg` 图片；今日头条把公式转成位图（头条服务端
//! 渲染不认公式源码，也不接受 SVG 图片，只接受位图）。
//!
//! 图片统一以 PNG / JPEG 位图 data URI 内嵌：本地文件与文档里已内嵌的 `data:`
//! 图片都会先自动缩放到平台正文尺寸并重编码（桌面与启用 `web-image-optimize`
//! 的 Web 构建），SVG（含 Mermaid、公式）在原生端栅格化为 PNG，避免平台编辑器
//! 无法上传矢量图或超大 base64 导致「网络异常」。Mermaid 在未启用栅格化时回退
//! 等宽源码。

use std::path::Path;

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

/// 富文本排版结果统计：用于复制后提示内容总大小与图片压缩效果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RichHtmlStats {
    /// 生成的 HTML 片段总字节数（含内嵌图片的 base64）。
    pub(crate) total_bytes: usize,
    /// 内嵌的本地图片张数。
    pub(crate) image_count: usize,
    /// 内嵌图片压缩后的原始字节合计（未计 base64 膨胀）。
    pub(crate) image_bytes: usize,
    /// 内嵌图片压缩前的原始字节合计。
    pub(crate) original_image_bytes: usize,
    /// 实际触发自动压缩的图片张数。
    pub(crate) optimized_images: usize,
    /// 压缩后单张仍超过 [`RICH_IMAGE_OVERSIZE_BYTES`] 的图片张数（平台可能拒收）。
    pub(crate) oversized_images: usize,
}

/// 富文本排版输出：HTML 片段与体积统计。
#[derive(Clone, Debug)]
pub(crate) struct RichHtmlOutput {
    pub(crate) html: String,
    pub(crate) stats: RichHtmlStats,
}

/// 复制排版体积告警阈值：HTML 片段超过该值后粘贴到内容平台容易上传失败，
/// 同时作为复制前弹窗询问是否压缩图片的触发值。
pub(crate) const RICH_COPY_WARN_BYTES: usize = 5 * 1024 * 1024;
/// 单张内嵌图片的体积上限告警：超过 5MB 时提示风险（与总大小告警值保持一致）。
pub(crate) const RICH_IMAGE_OVERSIZE_BYTES: usize = 5 * 1024 * 1024;
/// 内嵌图片 data URI 解码前的 base64 文本长度上限（解码后约 33MB）。
/// 超过上限不主动解码做压缩，直接原样透传，避免复制超大内嵌图片时额外
/// 分配数十 MB 内存；真正的超限告警仍由 HTML 总体积提示兜底。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_DATA_URI_MAX_BASE64_BYTES: usize = 44 * 1024 * 1024;
/// 单张图片解码分配上限：Android 等移动端内存紧张，避免超大像素图在
/// 压缩时触发 512MB 级解码分配导致闪退。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_DECODE_MAX_ALLOC: u64 = 128 * 1024 * 1024;
/// 单张图片像素宽/高上限（与长截图目标上限同量级，超出视为异常或超大原图）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_DECODE_MAX_DIMENSION: u32 = 16384;

/// 把字节数格式化成易读大小（桌面 / Web 提示文案共用）。
pub(crate) fn format_size(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{:.1} MB", value / (KB * KB))
    }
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

/// 把 Markdown 渲染为可直接写入剪贴板 `text/html` 的片段（不含统计）。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn render_rich_html(
    markdown: &str,
    platform: RichPlatform,
    base_dir: Option<&Path>,
) -> String {
    render_rich_html_report(markdown, platform, base_dir, false).html
}

/// 把 Markdown 渲染为可直接写入剪贴板 `text/html` 的片段，并返回体积统计。
///
/// 返回的是**片段**而非完整文档：外层包 `<section>` 承载根样式，调用方不需要
/// 再补 `<html>/<head>`，粘贴到平台编辑器时也不会带进页面级标签。
///
/// `compress_images` 为 `true` 时才把大图缩放到平台正文宽度并重编码；为 `false`
/// 时按原始字节内嵌（由调用方在复制前询问用户，不静默压缩）。无论是否压缩，
/// 统计都会记录图片原始大小，供复制后提示与超限告警使用。
pub(crate) fn render_rich_html_report(
    markdown: &str,
    platform: RichPlatform,
    #[cfg_attr(target_family = "wasm", allow(unused_variables))] base_dir: Option<&Path>,
    compress_images: bool,
) -> RichHtmlOutput {
    let blocks = parse_blocks(markdown);
    let mut ctx = RenderCtx {
        platform,
        base_dir,
        list_depth: 0,
        out: String::new(),
        stats: RichHtmlStats::default(),
        compress_images,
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
    let mut stats = ctx.stats;
    stats.total_bytes = ctx.out.len();
    RichHtmlOutput {
        html: ctx.out,
        stats,
    }
}

struct RenderCtx<'a> {
    platform: RichPlatform,
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    base_dir: Option<&'a Path>,
    /// 列表嵌套深度；公众号在深度大于 1 时把嵌套列表扁平化为 section。
    list_depth: usize,
    out: String,
    stats: RichHtmlStats,
    /// 是否对图片做自动缩放 / 重编码（由复制前的用户确认决定）。
    compress_images: bool,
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
            // 公众号 / 知乎 / 头条都以位图上传图片，SVG data URI 会被拒绝导致上传失败；
            // 原生端先栅格化成 PNG 再内嵌。
            #[cfg(any(feature = "export-pdf", feature = "export-docx"))]
            if let Some(png) = super::mermaid::svg_to_png_bytes(&svg, 2.0) {
                let uri = data_uri("image/png", &png);
                self.out.push_str(&format!(
                    "<img src=\"{}\" alt=\"Mermaid\" style=\"{IMG}\">",
                    escape_html_text(&uri)
                ));
                return;
            }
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

    /// 本地图片 / 文档内嵌 `data:` 图片统一转成压缩后的 data URI；远程地址原样保留。
    ///
    /// 内嵌图片同样必须走压缩：以 `data:` 形式粘贴进文档的原图若原样透传，剪贴板
    /// 里的 HTML 会被 base64 再放大三分之一，粘贴到头条等平台时直接上传失败。
    fn resolve_image_src(&mut self, url: &str) -> String {
        if url.starts_with("data:") {
            return self.resolve_embedded_data_uri(url);
        }
        // Web 目标读不到本地文件，远程 / 本地路径原样透传。
        #[cfg(target_family = "wasm")]
        {
            url.to_string()
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if crate::net::is_remote_image_source(url) {
                return url.to_string();
            }
            // 先按扩展名判定是否图片，再决定读盘：`![视频](clip.mp4)` 这类
            // 指向本地音视频/大文件的图片语法不能把整个文件读进内存。
            let path = super::image::resolve_local_path(url, self.base_dir);
            let mime = mime_for_path(&path);
            if mime == "application/octet-stream" {
                return url.to_string();
            }
            let Some(bytes) = super::image::load_local_image_bytes(url, self.base_dir) else {
                return url.to_string();
            };
            self.embed_image_bytes(&bytes, mime)
        }
    }

    /// 处理文档里已经内嵌的 `data:` 图片：启用图片优化的构建先解码再缩放重编码，
    /// 其余构建保持原样透传。
    fn resolve_embedded_data_uri(&mut self, url: &str) -> String {
        #[cfg(any(
            feature = "export-pdf",
            feature = "export-docx",
            feature = "web-image-optimize"
        ))]
        {
            let Some((mime, data)) = parse_embedded_image_meta(url) else {
                return url.to_string();
            };
            let decoded_len = estimate_base64_decoded_len(data);
            // 只有需要压缩或需要栅格化 SVG 时才 base64 解码；普通原样复制直接
            // 透传原 data URI，仅按文本长度估算记录统计，避免复制大图时额外
            // 分配数倍内存（内嵌大图在移动端尤其容易吃紧）。
            let decoded = if self.compress_images || mime == "image/svg+xml" {
                decode_embedded_image_payload(data)
            } else {
                None
            };
            if let Some(bytes) = decoded {
                return self.embed_image_bytes(&bytes, mime);
            }
            // 未解码或超过解码上限（原样透传）：按估算字节记录统计供提示使用。
            self.stats.image_count += 1;
            self.stats.original_image_bytes += decoded_len;
            self.stats.image_bytes += decoded_len;
            if decoded_len > RICH_IMAGE_OVERSIZE_BYTES {
                self.stats.oversized_images += 1;
            }
            url.to_string()
        }
        #[cfg(not(any(
            feature = "export-pdf",
            feature = "export-docx",
            feature = "web-image-optimize"
        )))]
        {
            url.to_string()
        }
    }

    /// 把图片字节编码成 data URI 并记入体积统计（必要时自动压缩 / 栅格化 SVG）。
    fn embed_image_bytes(&mut self, bytes: &[u8], mime: &'static str) -> String {
        #[cfg(any(
            feature = "export-pdf",
            feature = "export-docx",
            feature = "web-image-optimize"
        ))]
        {
            let original_len = bytes.len();
            let mut final_bytes: Vec<u8> = bytes.to_vec();
            let mut final_mime = mime;
            let mut optimized = false;
            if mime == "image/svg+xml" {
                if let Some(png) = rasterize_svg_for_rich_text(bytes) {
                    final_bytes = png;
                    final_mime = "image/png";
                    optimized = true;
                }
            } else if self.compress_images
                && let Some(result) = optimize_image_for_rich_text(bytes, mime)
            {
                final_bytes = result.bytes;
                final_mime = result.mime;
                optimized = true;
            }
            self.stats.image_count += 1;
            self.stats.original_image_bytes += original_len;
            self.stats.image_bytes += final_bytes.len();
            if optimized {
                self.stats.optimized_images += 1;
            }
            if final_bytes.len() > RICH_IMAGE_OVERSIZE_BYTES {
                self.stats.oversized_images += 1;
            }
            data_uri(final_mime, &final_bytes)
        }
        #[cfg(not(any(
            feature = "export-pdf",
            feature = "export-docx",
            feature = "web-image-optimize"
        )))]
        {
            self.stats.image_count += 1;
            self.stats.original_image_bytes += bytes.len();
            self.stats.image_bytes += bytes.len();
            if bytes.len() > RICH_IMAGE_OVERSIZE_BYTES {
                self.stats.oversized_images += 1;
            }
            data_uri(mime, bytes)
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
    // 头条只接受位图公式图片：SVG 会被编辑器当成非法文件导致发布失败。
    #[cfg(any(feature = "export-pdf", feature = "export-docx"))]
    if let Some(png) = super::mermaid::svg_to_png_bytes(&svg, 2.0) {
        return Some(data_uri("image/png", &png));
    }
    Some(super::mermaid::svg_data_uri(&svg))
}

/// 复制排版体积估算结果（用于复制前判断是否达到告警值）。
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RichCopyEstimate {
    /// 复制后剪贴板 HTML 片段的大致总字节数（正文 + base64 图片）。
    pub(crate) total_bytes: usize,
    /// 需要内嵌的图片张数。
    pub(crate) image_count: usize,
}

/// 估算复制排版后的剪贴板总大小：正文按 Markdown 源长度估算，图片按内嵌 data URI
/// 计算（本地文件 base64 后约膨胀 1/3，已内嵌的 data URI 按原长度计）。
///
/// 仅用于复制前判断「是否达到告警值才弹窗」；未达到告警值时直接原样复制、不打断用户。
#[cfg(not(target_family = "wasm"))]
pub(crate) fn estimate_rich_copy(markdown: &str, base_dir: Option<&Path>) -> RichCopyEstimate {
    use super::{Block, Inline};

    fn walk_inline(
        inline: &[Inline],
        base_dir: Option<&Path>,
        raw_urls: &mut usize,
        encoded: &mut usize,
        image_count: &mut usize,
    ) {
        for node in inline {
            match node {
                Inline::Image { url, .. } => {
                    // 只有实际会内嵌的图片（data URI 或可读的本地图片文件）才
                    // 替换 URL 文本并按 base64 膨胀计入；音视频等非图片目标与
                    // 缺失/超限文件按原 URL 文本保留，不参与内嵌体积估算。
                    if let Some(bytes) = image_encoded_bytes(url, base_dir) {
                        *raw_urls += url.len();
                        *image_count += 1;
                        *encoded += bytes;
                    }
                }
                Inline::Strong(inner) | Inline::Emphasis(inner) | Inline::Strike(inner) => {
                    walk_inline(inner, base_dir, raw_urls, encoded, image_count);
                }
                _ => {}
            }
        }
    }

    fn walk_blocks(
        blocks: &[Block],
        base_dir: Option<&Path>,
        raw_urls: &mut usize,
        encoded: &mut usize,
        image_count: &mut usize,
    ) {
        for block in blocks {
            match block {
                Block::Heading { inline, .. } | Block::Paragraph(inline) => {
                    walk_inline(inline, base_dir, raw_urls, encoded, image_count);
                }
                Block::Quote(inner) => walk_blocks(inner, base_dir, raw_urls, encoded, image_count),
                Block::List { items, .. } => {
                    for item in items {
                        walk_blocks(&item.blocks, base_dir, raw_urls, encoded, image_count);
                    }
                }
                Block::Table { headers, rows, .. } => {
                    for cell in headers {
                        walk_inline(cell, base_dir, raw_urls, encoded, image_count);
                    }
                    for row in rows {
                        for cell in row {
                            walk_inline(cell, base_dir, raw_urls, encoded, image_count);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn image_encoded_bytes(url: &str, base_dir: Option<&Path>) -> Option<usize> {
        if url.starts_with("data:") {
            // 只有图片 data URI 才会按图片统计；data:video / data:audio 等
            // 渲染时同样原样透传，不参与图片数量与压缩提示。
            let is_image = url
                .as_bytes()
                .get(..11)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"data:image/"));
            return is_image.then_some(url.len());
        }
        if crate::net::is_remote_image_source(url) {
            // 远程图片不内嵌，保持远程地址原文。
            return None;
        }
        let path = super::image::resolve_local_path(url, base_dir);
        let Ok(metadata) = std::fs::metadata(&path) else {
            return None;
        };
        if !metadata.is_file() {
            return None;
        }
        let mime = mime_for_path(&path);
        if mime == "application/octet-stream" {
            return None;
        }
        // 超过内嵌上限的文件渲染时不会读入，这里同样不按内嵌计入。
        if metadata.len() > super::image::MAX_IMAGE_BYTES as u64 {
            return None;
        }
        // base64 每 3 字节输出 4 字符，外加 `data:<mime>;base64,` 前缀。
        let raw = metadata.len() as usize;
        Some(format!("data:{mime};base64,").len() + raw.div_ceil(3) * 4)
    }

    let (mut raw_urls, mut encoded, mut image_count) = (0, 0, 0);
    walk_blocks(
        &super::parse_blocks(markdown),
        base_dir,
        &mut raw_urls,
        &mut encoded,
        &mut image_count,
    );
    RichCopyEstimate {
        total_bytes: markdown
            .len()
            .saturating_sub(raw_urls)
            .saturating_add(encoded),
        image_count,
    }
}

/// 把字节编码成图片 data URI。
#[allow(dead_code)]
fn data_uri(mime: &str, bytes: &[u8]) -> String {
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// 解析内嵌图片 data URI 的 MIME 与 base64 正文（只接受常见图片 MIME）。
/// 不在这里解码，便于未压缩复制时仅估算体积、不做 base64 解码与重编码。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
fn parse_embedded_image_meta(source: &str) -> Option<(&'static str, &str)> {
    let payload = source.strip_prefix("data:")?;
    let (meta, data) = payload.split_once(',')?;
    let (mime, encoding) = meta.split_once(';')?;
    if !encoding.trim().eq_ignore_ascii_case("base64") || data.is_empty() {
        return None;
    }
    let mime = match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        "image/bmp" => "image/bmp",
        "image/tiff" => "image/tiff",
        "image/svg+xml" => "image/svg+xml",
        "image/x-icon" | "image/vnd.microsoft.icon" => "image/x-icon",
        _ => return None,
    };
    Some((mime, data))
}

/// 按 base64 文本长度估算解码后的字节数（四舍五入到字节，用于体积统计）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
fn estimate_base64_decoded_len(data: &str) -> usize {
    let trimmed = data.trim();
    let padding = trimmed
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count();
    (trimmed.len().saturating_mul(3) / 4).saturating_sub(padding.min(2))
}

/// 解码 base64 图片正文；超过上限直接放弃，避免超大 data URI 复制时
/// 一次性分配出几十 MB 的二进制数据。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
fn decode_embedded_image_payload(data: &str) -> Option<Vec<u8>> {
    let trimmed = data.trim();
    if trimmed.len() > RICH_DATA_URI_MAX_BASE64_BYTES {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(bytes)
}

/// 原生端把 SVG 图片栅格化为 PNG（Web 端没有 resvg / 字体库，保持原样）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
fn rasterize_svg_for_rich_text(bytes: &[u8]) -> Option<Vec<u8>> {
    #[cfg(all(
        not(target_family = "wasm"),
        any(feature = "export-pdf", feature = "export-docx")
    ))]
    {
        let svg = std::str::from_utf8(bytes).ok()?;
        super::mermaid::svg_to_png_bytes(svg, 2.0)
    }
    #[cfg(not(all(
        not(target_family = "wasm"),
        any(feature = "export-pdf", feature = "export-docx")
    )))]
    {
        let _ = bytes;
        None
    }
}

/// 嵌入富文本前自动压缩后的图片结果。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
struct OptimizedImage {
    bytes: Vec<u8>,
    mime: &'static str,
}

/// 富文本嵌图的最大宽度：内容平台正文宽度约 750–1080px，1280 已足够清晰且体积可控。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_MAX_WIDTH: u32 = 1280;
/// 超长截图的高度上限，避免把整页长图按原尺寸塞进剪贴板。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_MAX_HEIGHT: u32 = 4096;
/// 重编码 JPEG 质量：82 兼顾文字/照片观感与体积。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_JPEG_QUALITY: u8 = 82;
/// 小于该体积的 PNG/JPEG 不做重编码，避免无意义的画质损失与 CPU 开销。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_MIN_OPTIMIZE_BYTES: usize = 160 * 1024;
/// PNG 截图保留 PNG 的体积上限（超过后改压白底 JPEG，优先保证能上传）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_PNG_KEEP_MAX: usize = 1_200_000;
/// 单张嵌图目标上限：超过后继续等比缩小，避免平台单图上传失败。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
const RICH_IMAGE_TARGET_MAX: usize = 1_500_000;

/// 自动优化富文本内嵌图片：等比缩到平台正文适用的尺寸并重新编码。
///
/// 策略：动图（GIF）原样保留；小体积 PNG/JPEG 不重编码；WebP / BMP / TIFF /
/// ICO 等平台兼容性差的格式无论大小都转成 PNG / JPEG；不透明图片优先 JPEG；
/// PNG 截图在压缩后仍不超过 1.2MB 时保留 PNG 以维持文字锐利，透明 PNG 过大时
/// 改压白底 JPEG；结果仍超过目标体积时继续等比缩小。任何情况下只有结果确实
/// 比原图更小时才采用，否则返回 `None` 继续内嵌原图。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
fn optimize_image_for_rich_text(bytes: &[u8], mime: &str) -> Option<OptimizedImage> {
    if mime == "image/gif" {
        return None;
    }
    let native = matches!(mime, "image/png" | "image/jpeg");
    if native && bytes.len() < RICH_IMAGE_MIN_OPTIMIZE_BYTES {
        return None;
    }
    // 显式收紧解码上限：默认 512MB 分配上限在移动端可能直接 OOM，
    // 同时拒绝尺寸异常的超大原图。
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(RICH_IMAGE_DECODE_MAX_ALLOC);
    limits.max_image_width = Some(RICH_IMAGE_DECODE_MAX_DIMENSION);
    limits.max_image_height = Some(RICH_IMAGE_DECODE_MAX_DIMENSION);
    reader.limits(limits);
    let mut image = reader.decode().ok()?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return None;
    }
    let mut scale = 1.0_f64;
    if width > RICH_IMAGE_MAX_WIDTH {
        scale = RICH_IMAGE_MAX_WIDTH as f64 / width as f64;
    }
    if height as f64 * scale > RICH_IMAGE_MAX_HEIGHT as f64 {
        scale = RICH_IMAGE_MAX_HEIGHT as f64 / height as f64;
    }
    if scale < 1.0 {
        let target_w = ((width as f64 * scale).round() as u32).max(1);
        let target_h = ((height as f64 * scale).round() as u32).max(1);
        image = image.resize(target_w, target_h, image::imageops::FilterType::CatmullRom);
    }

    let mut candidate = encode_rich_image_candidate(&image, mime)?;
    // 仍然过大时继续等比缩小（最多两轮），避免超大噪点图把单图撑过平台限制。
    for _ in 0..2 {
        if candidate.0.len() <= RICH_IMAGE_TARGET_MAX {
            break;
        }
        let next_w = ((image.width() as f64 * 0.75).round() as u32).max(1);
        let next_h = ((image.height() as f64 * 0.75).round() as u32).max(1);
        if next_w >= image.width() || next_h >= image.height() {
            break;
        }
        image = image.resize(next_w, next_h, image::imageops::FilterType::CatmullRom);
        match encode_rich_image_candidate(&image, mime) {
            Some(next) => candidate = next,
            None => break,
        }
    }

    let (output, output_mime) = candidate;
    if output.is_empty() || output.len() >= bytes.len() {
        return None;
    }
    Some(OptimizedImage {
        bytes: output,
        mime: output_mime,
    })
}

/// 把解码后的图片编码为候选输出（PNG / JPEG 择优）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
fn encode_rich_image_candidate(
    image: &image::DynamicImage,
    mime: &str,
) -> Option<(Vec<u8>, &'static str)> {
    let has_alpha =
        image.color().has_alpha() && image.to_rgba8().pixels().any(|pixel| pixel.0[3] < 255);

    let mut jpeg = Vec::new();
    let jpeg_ok = {
        let rgb = if has_alpha {
            flatten_alpha_on_white(image)
        } else {
            image.to_rgb8()
        };
        let mut encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, RICH_IMAGE_JPEG_QUALITY);
        encoder.encode_image(&rgb).is_ok()
    };
    let mut png = Vec::new();
    let png_ok = if has_alpha || mime == "image/png" {
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .is_ok()
    } else {
        false
    };

    if has_alpha {
        if png_ok && png.len() <= RICH_IMAGE_PNG_KEEP_MAX {
            if jpeg_ok && jpeg.len() * 4 < png.len() * 3 {
                Some((jpeg, "image/jpeg"))
            } else {
                Some((png, "image/png"))
            }
        } else if jpeg_ok {
            // 透明 PNG 过大时压白底 JPEG：体积可控优先于保留透明通道。
            Some((jpeg, "image/jpeg"))
        } else if png_ok {
            Some((png, "image/png"))
        } else {
            None
        }
    } else if png_ok && png.len() <= RICH_IMAGE_PNG_KEEP_MAX {
        // 截图类 PNG 保留文字锐利；仅在 JPEG 明显更小或 PNG 超限时换 JPEG。
        if jpeg_ok && jpeg.len() * 4 < png.len() * 3 {
            Some((jpeg, "image/jpeg"))
        } else {
            Some((png, "image/png"))
        }
    } else if jpeg_ok {
        Some((jpeg, "image/jpeg"))
    } else if png_ok {
        Some((png, "image/png"))
    } else {
        None
    }
}

/// 把带透明通道的图片压到白底，供 JPEG 编码使用。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "web-image-optimize"
))]
fn flatten_alpha_on_white(image: &image::DynamicImage) -> image::RgbImage {
    let rgba = image.to_rgba8();
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (dst, src) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = src.0[3] as u32;
        let blend =
            |channel: u8| -> u8 { ((channel as u32 * alpha + 255 * (255 - alpha)) / 255) as u8 };
        *dst = image::Rgb([blend(src.0[0]), blend(src.0[1]), blend(src.0[2])]);
    }
    rgb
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
        // 桌面端 ratex 可用时栅格化为 PNG 图片，Web 端回退等宽源码；两种都保留公式内容。
        #[cfg(not(target_family = "wasm"))]
        assert!(
            html.contains("data:image/png;base64,"),
            "桌面端头条公式应转 PNG 图片: {html}"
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
    fn report_counts_total_bytes_without_images() {
        let output =
            render_rich_html_report("# 标题\n\n正文\n", RichPlatform::Generic, None, false);
        assert_eq!(output.stats.total_bytes, output.html.len());
        assert_eq!(output.stats.image_count, 0);
        assert_eq!(output.stats.optimized_images, 0);
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
    }

    #[cfg(any(
        feature = "export-pdf",
        feature = "export-docx",
        feature = "web-image-optimize"
    ))]
    #[test]
    fn large_local_image_is_downscaled_and_compressed_before_embedding() {
        let root = std::env::temp_dir().join(format!("rumark-rich-img-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        // 1600x1200 伪随机像素 PNG：原始体积数 MB，远超自动优化阈值。
        let mut img = image::RgbImage::new(1600, 1200);
        let mut state: u32 = 0x1234_5678;
        for pixel in img.pixels_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (state >> 24) as u8;
            let g = (state >> 16) as u8;
            let b = (state >> 8) as u8;
            *pixel = image::Rgb([r, g, b]);
        }
        let path = root.join("big.png");
        img.save(&path).expect("write png");
        let original_size = std::fs::metadata(&path).expect("metadata").len() as usize;
        assert!(
            original_size > 200 * 1024,
            "测试图应足够大: {original_size}"
        );

        let markdown = "![大图](big.png)\n";
        let output = render_rich_html_report(markdown, RichPlatform::Toutiao, Some(&root), true);
        assert_eq!(output.stats.image_count, 1);
        assert_eq!(output.stats.optimized_images, 1);
        assert_eq!(output.stats.original_image_bytes, original_size);
        assert!(
            output.stats.image_bytes < original_size / 2,
            "压缩后应明显变小: {} vs {original_size}",
            output.stats.image_bytes
        );
        assert!(
            output.html.contains("data:image/jpeg;base64,")
                || output.html.contains("data:image/png;base64,"),
            "应内嵌压缩后的位图"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(any(
        feature = "export-pdf",
        feature = "export-docx",
        feature = "web-image-optimize"
    ))]
    #[test]
    fn embedded_data_uri_image_is_optimized_and_counted() {
        fn noisy_png(width: u32, height: u32) -> Vec<u8> {
            let mut img = image::RgbImage::new(width, height);
            let mut state: u32 = 0x9e37_79b9;
            for pixel in img.pixels_mut() {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *pixel = image::Rgb([(state >> 24) as u8, (state >> 16) as u8, (state >> 8) as u8]);
            }
            let mut png = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .expect("encode png");
            png
        }
        let original = noisy_png(1600, 1200);
        assert!(
            original.len() > 200 * 1024,
            "测试图应足够大: {}",
            original.len()
        );
        let uri = data_uri("image/png", &original);
        let markdown = format!("![内嵌大图]({uri})\n");
        let output = render_rich_html_report(&markdown, RichPlatform::Toutiao, None, true);
        assert_eq!(output.stats.image_count, 1, "内嵌图片应计入统计");
        assert_eq!(output.stats.optimized_images, 1, "内嵌图片应被自动压缩");
        assert_eq!(output.stats.original_image_bytes, original.len());
        assert!(
            output.stats.image_bytes < original.len() / 2,
            "压缩后应明显变小: {} vs {}",
            output.stats.image_bytes,
            original.len()
        );
        assert!(!output.html.contains(&uri), "不应原样透传未压缩的 data URI");
        assert_eq!(output.stats.oversized_images, 0);

        // 未确认压缩时应按原样内嵌，但仍计入统计（供提示与体积告警使用）。
        let raw = render_rich_html_report(&markdown, RichPlatform::Toutiao, None, false);
        assert_eq!(raw.stats.image_count, 1);
        assert_eq!(raw.stats.optimized_images, 0);
        assert!(raw.html.contains(&uri), "不压缩时应原样内嵌 data URI");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn estimate_counts_copy_size_with_base64_expansion() {
        let root = std::env::temp_dir().join(format!("rumark-est-img-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        std::fs::write(root.join("a.png"), vec![0_u8; 4096]).expect("write");
        let payload = "A".repeat(400);
        let embedded = format!("data:image/png;base64,{payload}");
        let markdown = format!("![本地](a.png)\n\n![内嵌]({embedded})\n");
        let estimate = estimate_rich_copy(&markdown, Some(&root));
        assert_eq!(estimate.image_count, 2);
        // 本地 4096 字节 PNG → base64 5464 字符 + 前缀 22；内嵌 data URI 按原长。
        let local_encoded = "data:image/png;base64,".len() + 4096_usize.div_ceil(3) * 4;
        let expected =
            markdown.len() - "a.png".len() - embedded.len() + local_encoded + embedded.len();
        assert_eq!(estimate.total_bytes, expected);
        let _ = std::fs::remove_dir_all(root);
        // 纯文本小文档远低于告警值。
        let small = estimate_rich_copy("# 标题\n\n正文\n", None);
        assert_eq!(small.image_count, 0);
        assert!(small.total_bytes < RICH_COPY_WARN_BYTES);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn local_video_or_audio_reference_is_not_read_or_embedded() {
        let root = std::env::temp_dir().join(format!("rumark-media-ref-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        std::fs::write(root.join("clip.mp4"), b"fake mp4 payload").expect("write");
        let markdown = "![视频](clip.mp4)\n\n[音频](voice.mp3)\n";
        let output = render_rich_html_report(markdown, RichPlatform::Generic, Some(&root), true);
        assert_eq!(output.stats.image_count, 0, "音视频不应计入内嵌图片");
        assert_eq!(output.stats.original_image_bytes, 0);
        assert!(
            output.html.contains("src=\"clip.mp4\""),
            "本地视频路径应原样保留而不是内嵌: {}",
            output.html
        );
        assert!(!output.html.contains("data:"), "不应产生 data URI");
        assert!(output.html.contains("href=\"voice.mp3\""));
        let estimate = estimate_rich_copy(markdown, Some(&root));
        assert_eq!(estimate.image_count, 0);
        assert!(
            estimate.total_bytes < RICH_COPY_WARN_BYTES,
            "纯文本音视频链接不应触发大内容告警"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn oversized_local_image_is_skipped_without_loading() {
        let root = std::env::temp_dir().join(format!("rumark-huge-img-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let path = root.join("huge.png");
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(33 * 1024 * 1024).expect("set len");
        drop(file);
        let markdown = "![大图](huge.png)\n";
        let output = render_rich_html_report(markdown, RichPlatform::Generic, Some(&root), true);
        assert_eq!(output.stats.image_count, 0, "超大图片不应读入内存内嵌");
        assert!(output.html.contains("src=\"huge.png\""));
        assert!(!output.html.contains("data:image/png"));
        let estimate = estimate_rich_copy(markdown, Some(&root));
        assert!(
            estimate.total_bytes < RICH_COPY_WARN_BYTES,
            "未内嵌的超大文件不应触发大内容告警"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn mermaid_embeds_bitmap_on_desktop() {
        let html = render_rich_html(
            "```mermaid\nflowchart TD\n  A --> B\n```\n",
            RichPlatform::Toutiao,
            None,
        );
        // 桌面端应栅格化为 PNG 位图；Web 端仍回退等宽源码。
        #[cfg(all(
            not(target_family = "wasm"),
            any(feature = "export-pdf", feature = "export-docx")
        ))]
        assert!(
            html.contains("data:image/png;base64,"),
            "Mermaid 应转 PNG 位图: {html}"
        );
        #[cfg(all(
            not(target_family = "wasm"),
            any(feature = "export-pdf", feature = "export-docx")
        ))]
        assert!(!html.contains("data:image/svg+xml"), "不应内嵌 SVG: {html}");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn toutiao_math_embeds_png_bitmap() {
        let html = render_rich_html("$x^2$", RichPlatform::Toutiao, None);
        assert!(
            html.contains("data:image/png;base64,"),
            "公式应为 PNG 位图: {html}"
        );
        assert!(
            !html.contains("data:image/svg+xml"),
            "公式不应是 SVG: {html}"
        );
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
