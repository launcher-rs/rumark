//! 纯 Rust 的 Markdown 到 PDF 渲染（`export-pdf` feature 门控）。
//!
//! 不依赖浏览器：经共享块模型手排 A4 版面，中文经内嵌子集中文字体呈现。
//! 字体来源按序为：构建时 `assets/fonts/` 自备字体（build.rs 命中即内嵌，
//! OFL 的 Noto Sans SC 优先）→ 各平台系统字体目录 → 纯英文文档回退内置
//! Helvetica。含中文但找不到中文字体时返回可操作错误，而非输出乱码方框。

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use anyhow::anyhow;
use printpdf::{
    BuiltinFont, Color, Line, LinePoint, Mm, Op, PaintMode, ParsedFont, PdfDocument, PdfFontHandle,
    PdfPage, PdfSaveOptions, Point, Pt, RawImage, RawImageData, RawImageFormat, Rect, Rgb,
    TextItem, XObjectTransform,
};

use super::{Align, Block, ExportOptions, Inline, collect_headings, inline_text, parse_blocks};

/// A4 纸张（毫米）。
const PAGE_WIDTH_MM: f32 = 210.0;
const PAGE_HEIGHT_MM: f32 = 297.0;
/// 正文与各级标题字号（pt）。
const BODY_PT: f32 = 10.5;
const CODE_PT: f32 = 9.0;
const SMALL_PT: f32 = 9.5;

/// 毫米与 PDF 点换算：1pt ≈ 0.3528mm（1 英寸 = 25.4mm = 72pt）。
/// 注意区别于 96dpi 屏幕像素的 mm/px ≈ 0.2646，二者混用会让版心宽度偏差约 1.33 倍。
const MM_PER_PT: f32 = 0.3528;
const PT_PER_MM: f32 = 2.8346;

/// PDF 打印样式：页边距、正文字号与页眉页脚。
///
/// 由偏好设置提供，越界 / 非有限值在 [`PdfStyle::sanitized`] 中收敛到默认范围。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PdfStyle {
    /// 四周边距（毫米）。
    pub(crate) margin_mm: f32,
    /// 正文字号（pt，其余字号按同一比例缩放）。
    pub(crate) font_size_pt: f32,
    /// 页眉文本（空串不绘制）。
    pub(crate) header: String,
    /// 页脚文本（空串不绘制）。
    pub(crate) footer: String,
}

impl Default for PdfStyle {
    fn default() -> Self {
        Self {
            margin_mm: crate::config::PDF_MARGIN_DEFAULT,
            font_size_pt: crate::config::PDF_FONT_SIZE_DEFAULT,
            header: String::new(),
            footer: String::new(),
        }
    }
}

impl PdfStyle {
    /// 收敛越界与 NaN，并去掉页眉页脚首尾空白。
    pub(crate) fn sanitized(mut self) -> Self {
        let margin = if self.margin_mm.is_finite() {
            self.margin_mm
        } else {
            crate::config::PDF_MARGIN_DEFAULT
        };
        self.margin_mm = margin.clamp(crate::config::PDF_MARGIN_MIN, crate::config::PDF_MARGIN_MAX);
        let font_size = if self.font_size_pt.is_finite() {
            self.font_size_pt
        } else {
            crate::config::PDF_FONT_SIZE_DEFAULT
        };
        self.font_size_pt = font_size.clamp(
            crate::config::PDF_FONT_SIZE_MIN,
            crate::config::PDF_FONT_SIZE_MAX,
        );
        self.header = self.header.trim().to_string();
        self.footer = self.footer.trim().to_string();
        self
    }

    /// 从应用偏好读取（后台导出线程也能安全调用）。
    fn from_preferences() -> Self {
        crate::config::read_app_preferences()
            .map(|preferences| Self {
                margin_mm: preferences.pdf_margin_mm,
                font_size_pt: preferences.pdf_font_size,
                header: preferences.pdf_header,
                footer: preferences.pdf_footer,
            })
            .unwrap_or_default()
            .sanitized()
    }
}

/// 把 Markdown 渲染为完整 PDF 字节（含中文子集字体）。
pub(crate) fn render_pdf_bytes(markdown: &str, options: &ExportOptions) -> anyhow::Result<Vec<u8>> {
    render_pdf_bytes_with_style(markdown, options, PdfStyle::from_preferences())
}

/// 按指定打印样式渲染（测试与导出共用）。
fn render_pdf_bytes_with_style(
    markdown: &str,
    options: &ExportOptions,
    style: PdfStyle,
) -> anyhow::Result<Vec<u8>> {
    let blocks = parse_blocks(markdown);
    let fonts = Fonts::load(markdown)?;
    // 外嵌字体在文档级注册一次，各行复用句柄（子集化在保存时自动完成）。
    let mut doc = PdfDocument::new(&options.title);
    let font = match &fonts.parsed {
        Some(parsed) => PdfFontHandle::External(doc.add_font(parsed)),
        None => PdfFontHandle::Builtin(BuiltinFont::Helvetica),
    };
    let mut layout = Layout::new(&fonts, font, &mut doc, options.base_dir.clone(), style);
    if options.include_toc {
        layout.push_toc(&collect_headings(&blocks));
    }
    layout.push_blocks(&blocks, 0);
    layout.finish()
}

/// 缺中文字体标记错误（调用方据此切换 i18n 文案，而非解析字符串）。
#[derive(Debug)]
pub(crate) struct MissingCjkFont;

impl std::fmt::Display for MissingCjkFont {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "missing CJK font")
    }
}

impl std::error::Error for MissingCjkFont {}

/// 是否缺中文字体错误（中文 PDF 特有，调用方映射为本地化提示）。
pub(crate) fn is_missing_cjk_font(error: &anyhow::Error) -> bool {
    error.downcast_ref::<MissingCjkFont>().is_some()
}

/// 渲染用字体：中文外嵌字体缺席且文档含中文时直接报错。
struct Fonts {
    parsed: Option<Arc<ParsedFont>>,
    units_per_em: f32,
    space_width_units: f32,
}

/// 进程内共享的已解析字体。CJK 字体动辄数十 MB，每次导出重新读盘并解析
/// 会把「点一次导出」变成数百毫秒的纯 CPU 开销；解析结果只读，可安全复用。
#[derive(Clone)]
struct CachedCjkFont {
    parsed: Arc<ParsedFont>,
    units_per_em: f32,
    space_width_units: f32,
}

/// 只缓存解析成功的字体；「找不到字体」与解析失败都不缓存，下次导出会
/// 重新探测，这样用户补齐/修复字体后无需重启应用即可恢复。
static CJK_FONT_CACHE: Mutex<Option<CachedCjkFont>> = Mutex::new(None);
/// 字体探测/解析次数（测试用：缓存预热后连续多次导出不应再增加）。
static CJK_FONT_PARSES: AtomicUsize = AtomicUsize::new(0);

/// 解析单个候选字体；解析失败返回 `Ok(None)`，让调用方继续尝试下一个候选，
/// 避免某个 TTC 面不兼容直接把整个 PDF 导出打断。
fn parse_cjk_font(bytes: &[u8], index: usize) -> Option<CachedCjkFont> {
    let mut warnings = Vec::new();
    let parsed = ParsedFont::from_bytes(bytes, index, &mut warnings)?;
    let metrics = parsed.get_font_metrics();
    let units_per_em = metrics.units_per_em.max(1) as f32;
    let space_width_units = parsed
        .lookup_glyph_index(' ' as u32)
        .and_then(|gid| parsed.get_glyph_width_internal(gid))
        .map(|width| width as f32)
        .unwrap_or(units_per_em / 4.0);
    Some(CachedCjkFont {
        parsed: Arc::new(parsed),
        units_per_em,
        space_width_units,
    })
}

fn cached_cjk_font() -> Option<CachedCjkFont> {
    // 冷缓存时在锁内探测并解析：多窗口同时导出只解析一次，不重复读盘/解析
    // 数十 MB 字体；锁毒化时取回内部值继续，避免一次 panic 让导出永久失效。
    let mut cache = CJK_FONT_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(font) = cache.as_ref() {
        return Some(font.clone());
    }
    // 缓存未命中（或上次失败/没有字体）：重新探测并解析。
    CJK_FONT_PARSES.fetch_add(1, Ordering::Relaxed);
    if let Some((bytes, index, _)) = bundled_cjk_font()
        && let Some(cached) = parse_cjk_font(&bytes, index)
    {
        *cache = Some(cached.clone());
        return Some(cached);
    }
    for (path, index) in system_cjk_candidates() {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Some(cached) = parse_cjk_font(&bytes, index) {
            *cache = Some(cached.clone());
            return Some(cached);
        }
    }
    None
}

impl Fonts {
    /// 按内嵌 → 系统 → 内置的顺序加载字体，命中进程级缓存时零解析。
    fn load(markdown: &str) -> anyhow::Result<Self> {
        match cached_cjk_font() {
            Some(font) => Ok(Self {
                parsed: Some(font.parsed.clone()),
                units_per_em: font.units_per_em,
                space_width_units: font.space_width_units,
            }),
            None if contains_cjk(markdown) => Err(MissingCjkFont.into()),
            // 纯英文文档回退内置 Helvetica 的既有度量。
            None => Ok(Self {
                parsed: None,
                units_per_em: 1000.0,
                space_width_units: 278.0,
            }),
        }
    }

    /// 字符串排印宽度（pt），按字形 advance 累加，缺字按半角空格回退。
    fn text_width_pt(&self, text: &str, size_pt: f32) -> f32 {
        let mut units = 0.0f32;
        for ch in text.chars() {
            let gid = self
                .parsed
                .as_ref()
                .and_then(|font| font.lookup_glyph_index(ch as u32));
            let width = gid
                .and_then(|gid| self.parsed.as_ref()?.get_glyph_width_internal(gid))
                .map(|width| width as f32)
                .unwrap_or(self.space_width_units);
            units += width;
        }
        units / self.units_per_em * size_pt
    }
}

/// 构建时内嵌的中文字体（`assets/fonts/` 有字体文件时由 build.rs 注入）。
fn bundled_cjk_font() -> Option<(Vec<u8>, usize, String)> {
    #[cfg(rumark_bundled_cjk)]
    {
        let bytes = include_bytes!(env!("RUMARK_BUNDLED_CJK_PATH")).to_vec();
        return Some((bytes, 0, "内嵌字体".to_string()));
    }
    #[cfg(not(rumark_bundled_cjk))]
    {
        None
    }
}

/// 用户选择的界面字体对应的字体文件（尽力匹配常见中文字体族）。
///
/// 只做文件名映射：真正的可用性仍由后续读盘判断，匹配不到就返回空列表。
#[cfg(target_os = "windows")]
fn preferred_font_files(fonts_dir: &str) -> Vec<(String, usize)> {
    let Ok(preferences) = crate::config::read_app_preferences() else {
        return Vec::new();
    };
    let family = preferences.font_family.to_lowercase();
    if family.trim().is_empty() {
        return Vec::new();
    }
    let names: Vec<(&str, usize)> = if family.contains("yahei") || family.contains("雅黑") {
        vec![("msyh.ttc", 0)]
    } else if family.contains("simsun") || family.contains("宋体") {
        vec![("simsun.ttc", 0)]
    } else if family.contains("simhei") || family.contains("黑体") {
        vec![("simhei.ttf", 0)]
    } else if family.contains("kaiti") || family.contains("楷体") {
        vec![("simkai.ttf", 0)]
    } else if family.contains("fangsong") || family.contains("仿宋") {
        vec![("simfang.ttf", 0)]
    } else if family.contains("noto") {
        vec![
            ("NotoSansSC-VF.ttf", 0),
            ("NotoSansSC-Regular.ttf", 0),
            ("NotoSansSC-Regular.otf", 0),
        ]
    } else {
        Vec::new()
    };
    names
        .into_iter()
        .map(|(name, index)| (format!("{fonts_dir}\\{name}"), index))
        .collect()
}

/// 各平台系统目录的中文字体候选（OFL 的 Noto 优先，避免商用字体嵌入争议）。
fn system_cjk_candidates() -> Vec<(String, usize)> {
    #[cfg(target_os = "windows")]
    {
        let dir = std::env::var("SystemRoot")
            .map(|root| format!("{root}\\Fonts"))
            .unwrap_or_else(|_| "C:\\Windows\\Fonts".to_string());
        let mut candidates: Vec<(String, usize)> = Vec::new();
        if let Ok(path) = std::env::var("RUMARK_CJK_FONT") {
            candidates.push((path, 0));
        }
        // 用户在偏好里选过界面字体时，优先用同名字体，让导出观感一致。
        candidates.extend(preferred_font_files(&dir));
        candidates.extend(
            [
                ("NotoSansSC-Regular.ttf", 0),
                ("NotoSansSC-Regular.otf", 0),
                ("NotoSansSC-VF.ttf", 0),
                ("msyh.ttc", 0),
                ("simsun.ttc", 0),
                ("simhei.ttf", 0),
            ]
            .into_iter()
            .map(|(name, index)| (format!("{dir}\\{name}"), index)),
        );
        // 用户级安装的字体落在 LocalAppData，不一定同步进系统字体目录。
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            for (name, index) in [
                ("NotoSansSC-Regular.ttf", 0),
                ("NotoSansSC-Regular.otf", 0),
                ("NotoSansSC-VF.ttf", 0),
            ] {
                candidates.push((format!("{local}\\Microsoft\\Windows\\Fonts\\{name}"), index));
            }
        }
        candidates
    }
    #[cfg(target_os = "macos")]
    {
        let mut candidates: Vec<(String, usize)> = [
            ("/System/Library/Fonts/PingFang.ttc", 0),
            ("/System/Library/Fonts/Supplemental/Songti.ttc", 0),
            ("/Library/Fonts/NotoSansSC-Regular.otf", 0),
            ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
        ]
        .into_iter()
        .map(|(path, index)| (path.to_string(), index))
        .collect();
        if let Ok(path) = std::env::var("RUMARK_CJK_FONT") {
            candidates.insert(0, (path, 0));
        }
        candidates
    }
    #[cfg(target_os = "android")]
    {
        android_cjk_candidates()
    }
    #[cfg(all(
        not(target_os = "windows"),
        not(target_os = "macos"),
        not(target_os = "android")
    ))]
    {
        desktop_linux_cjk_candidates()
    }
}

/// WSL / 原生 Linux 的中文字体候选（桌面测试也会编译，便于跨平台回归）。
///
/// 精简 Linux（尤其 WSL 默认安装）的系统字体目录通常只有 DejaVu 等拉丁字体；
/// WSL 可直接读取 `/mnt/c/Windows/Fonts` 下的微软雅黑/黑体，与 Mermaid SVG
/// 栅格化共用同一份候选表，保证正文 PDF 与 Mermaid 图都不缺字。
#[cfg(all(
    not(target_os = "android"),
    any(test, all(not(target_os = "windows"), not(target_os = "macos")))
))]
fn desktop_linux_cjk_candidates() -> Vec<(String, usize)> {
    let mut candidates: Vec<(String, usize)> = Vec::new();
    // 自定义挂载点或非标准字体路径可通过环境变量指定（与 Mermaid 导出一致）。
    if let Ok(path) = std::env::var("RUMARK_CJK_FONT") {
        candidates.push((path, 0));
    }
    // NotoSansCJK-Regular.ttc 是 JP/KR/SC/TC 字体集合，简体中文面通常在下标 2。
    candidates.extend([
        (
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".to_string(),
            2,
        ),
        (
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc".to_string(),
            2,
        ),
    ]);
    candidates.extend(
        crate::svg_fonts::DESKTOP_CJK_FONT_CANDIDATES
            .iter()
            .map(|path| ((*path).to_string(), 0)),
    );
    candidates
}

/// Android 系统字体目录的中文字体候选（与 Linux 路径不同，Android 为只读 `/system/fonts`）。
///
/// AOSP 的 `NotoSansCJK-Regular.ttc` 是字体集合，面顺序为 JP/KR/SC/TC（再往后是 Mono），
/// 简体中文面固定在下标 2；单独的 `NotoSansSC` 文件与旧版 `DroidSansFallback` 用下标 0。
#[cfg(any(target_os = "android", test))]
fn android_cjk_candidates() -> Vec<(String, usize)> {
    [
        ("/system/fonts/NotoSansSC-Regular.ttf", 0),
        ("/system/fonts/NotoSansSC-Regular.otf", 0),
        ("/system/fonts/NotoSansCJKsc-Regular.otf", 0),
        ("/system/fonts/NotoSansCJK-Regular.ttc", 2),
        ("/system/fonts/NotoSerifCJKsc-Regular.otf", 0),
        ("/system/fonts/NotoSerifCJK-Regular.ttc", 2),
        ("/system/fonts/DroidSansFallbackFull.ttf", 0),
        ("/system/fonts/DroidSansFallback.ttf", 0),
        ("/product/fonts/NotoSansCJK-Regular.ttc", 2),
    ]
    .into_iter()
    .map(|(path, index)| (path.to_string(), index))
    .collect()
}

/// 文档是否含中文字符（含全角标点与日文假名，排版同按等宽处理）。
fn contains_cjk(text: &str) -> bool {
    // 注：`\u{3000}` 全角空格与假名区落在 `\u{2E80}`..=`\u{9FFF}` 内，不再单列。
    text.chars().any(|ch| {
        matches!(ch,
            '\u{2E80}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{2A6DF}'
            | '\u{FF00}'..='\u{FFEF}')
    })
}

/// 版面装配：把块流转成逐页操作序列（文本节按行独立开关，保证混排合法）。
struct Layout<'a> {
    fonts: &'a Fonts,
    font: PdfFontHandle,
    /// 图片 XObject 需在文档级注册，装配期直接持有文档引用。
    doc: &'a mut PdfDocument,
    base_dir: Option<PathBuf>,
    pages: Vec<Vec<Op>>,
    cursor_mm: f32,
    /// 打印样式（边距 / 字号 / 页眉页脚）。
    style: PdfStyle,
}

/// 正文灰与点缀色（浅底打印友好）。
fn ink() -> Color {
    gray(0.12)
}

/// 次级文字灰。
fn secondary_ink() -> Color {
    gray(0.38)
}

/// 代码块底灰。
fn code_fill() -> Color {
    gray(0.95)
}

/// 表头底灰。
fn head_fill() -> Color {
    gray(0.93)
}

/// 引用竖线蓝。
fn quote_bar() -> Color {
    Color::Rgb(Rgb {
        r: 0.04,
        g: 0.41,
        b: 0.85,
        icc_profile: None,
    })
}

/// 网格线灰。
fn grid_ink() -> Color {
    gray(0.72)
}

/// 灰度色构造（0 黑 ~ 1 白）。
fn gray(value: f32) -> Color {
    Color::Rgb(Rgb {
        r: value,
        g: value,
        b: value,
        icc_profile: None,
    })
}

impl<'a> Layout<'a> {
    /// 新建装配器（首页光标置于上边距）。
    fn new(
        fonts: &'a Fonts,
        font: PdfFontHandle,
        doc: &'a mut PdfDocument,
        base_dir: Option<PathBuf>,
        style: PdfStyle,
    ) -> Self {
        let cursor_mm = style.margin_mm;
        Self {
            fonts,
            font,
            doc,
            base_dir,
            pages: vec![Vec::new()],
            cursor_mm,
            style,
        }
    }

    /// 版心宽度（毫米）。
    fn content_width_mm(&self) -> f32 {
        PAGE_WIDTH_MM - self.style.margin_mm * 2.0
    }

    /// 正文区底部边界（距页顶毫米）。
    fn bottom_mm(&self) -> f32 {
        PAGE_HEIGHT_MM - self.style.margin_mm
    }

    /// 字号缩放比例：正文偏好字号相对默认正文字号。
    fn font_scale(&self) -> f32 {
        self.style.font_size_pt / BODY_PT
    }

    fn body_pt(&self) -> f32 {
        BODY_PT * self.font_scale()
    }

    fn code_pt(&self) -> f32 {
        CODE_PT * self.font_scale()
    }

    fn small_pt(&self) -> f32 {
        SMALL_PT * self.font_scale()
    }

    /// 距页顶毫米转 PDF 坐标纵轴（原点左下）。
    fn pdf_y_mm(from_top_mm: f32) -> Mm {
        Mm(PAGE_HEIGHT_MM - from_top_mm)
    }

    /// 确保后续 `need_mm` 高度能容纳，否则换页（段前避寡）。
    fn ensure_space(&mut self, need_mm: f32) {
        if self.cursor_mm + need_mm > self.bottom_mm() {
            self.pages.push(Vec::new());
            self.cursor_mm = self.style.margin_mm;
        }
    }

    /// 换页（显式分页或超长内容兜底）。
    fn new_page(&mut self) {
        self.pages.push(Vec::new());
        self.cursor_mm = self.style.margin_mm;
    }

    /// 纵向留白（跨页时钳到页顶）。
    fn gap(&mut self, mm: f32) {
        self.cursor_mm += mm;
        if self.cursor_mm > self.bottom_mm() {
            self.new_page();
        }
    }

    /// 输出一行文本（独立文本节；`x_mm` 为行左缘）。
    fn text_line(
        &mut self,
        x_mm: f32,
        text: &str,
        size_pt: f32,
        color: Color,
        font: PdfFontHandle,
    ) {
        if text.is_empty() {
            return;
        }
        let line_mm = size_pt * MM_PER_PT;
        self.ensure_space(line_mm + 1.0);
        let y = Self::pdf_y_mm(self.cursor_mm + line_mm * 0.8);
        self.pages.last_mut().expect("至少一页").extend([
            Op::StartTextSection,
            Op::SetTextCursor {
                pos: Point::new(Mm(x_mm), y),
            },
            Op::SetFont {
                font,
                size: Pt(size_pt),
            },
            Op::SetLineHeight { lh: Pt(size_pt) },
            Op::SetFillColor { col: color },
            Op::ShowText {
                items: vec![TextItem::Text(text.to_string())],
            },
            Op::EndTextSection,
        ]);
        self.cursor_mm += line_mm;
    }

    /// 输出横线（分隔线/表格网格共用）。
    fn rule_line(&mut self, x_mm: f32, width_mm: f32, color: Color) {
        self.ensure_space(3.0);
        let y = Self::pdf_y_mm(self.cursor_mm + 1.0);
        self.pages.last_mut().expect("至少一页").extend([
            Op::SetOutlineColor { col: color },
            Op::DrawLine {
                line: Line {
                    points: vec![
                        LinePoint {
                            p: Point::new(Mm(x_mm), y),
                            bezier: false,
                        },
                        LinePoint {
                            p: Point::new(Mm(x_mm + width_mm), y),
                            bezier: false,
                        },
                    ],
                    is_closed: false,
                },
            },
        ]);
        self.cursor_mm += 3.0;
    }

    /// 输出填充矩形（代码底/表头底/引用竖线共用，y 为矩形顶）。
    fn fill_rect(&mut self, x_mm: f32, top_mm: f32, width_mm: f32, height_mm: f32, color: Color) {
        self.pages.last_mut().expect("至少一页").extend([
            Op::SetFillColor { col: color },
            Op::DrawRectangle {
                rectangle: Rect {
                    x: Pt(x_mm * PT_PER_MM),
                    y: Pt((PAGE_HEIGHT_MM - top_mm - height_mm) * PT_PER_MM),
                    width: Pt(width_mm * PT_PER_MM),
                    height: Pt(height_mm * PT_PER_MM),
                    mode: Some(PaintMode::Fill),
                    winding_order: None,
                },
            },
        ]);
    }

    /// 插入目录页（无标题时跳过；条目按层级缩进）。
    fn push_toc(&mut self, headings: &[(u8, String)]) {
        if headings.is_empty() {
            return;
        }
        self.gap(2.0);
        // 目录标题行用稍大字号，并与正文拉开间距。
        self.ensure_space(12.0);
        // 目录自身不计入后续标题收集（直接操作块外）。
        let ops_font = self.font_handle();
        self.text_line(self.style.margin_mm, "目录", 15.0, ink(), ops_font);
        self.gap(3.0);
        for (level, label) in headings {
            let indent = ((*level).clamp(1, 6) as f32 - 1.0) * 7.0;
            let width_mm = self.content_width_mm() - indent;
            let toc_pt = self.small_pt() + self.font_scale();
            for line in self.wrap_text(label, toc_pt, width_mm) {
                let ops_font = self.font_handle();
                self.text_line(
                    self.style.margin_mm + indent,
                    &line,
                    toc_pt,
                    ink(),
                    ops_font,
                );
            }
            self.gap(0.8);
        }
        self.gap(4.0);
    }

    /// 当前字体句柄（文档级注册一次，各行克隆复用）。
    fn font_handle(&self) -> PdfFontHandle {
        self.font.clone()
    }

    /// 顶层块流装配（含层级缩进）。
    fn push_blocks(&mut self, blocks: &[Block], depth: u32) {
        for block in blocks {
            self.push_block(block, depth);
        }
    }

    /// 单个块装配。
    fn push_block(&mut self, block: &Block, depth: u32) {
        let indent = (depth as f32 * 6.0).min(24.0);
        let x = self.style.margin_mm + indent;
        let width = self.content_width_mm() - indent;
        match block {
            // 手动分页：强制换页，后续内容从新页开始。
            Block::PageBreak => self.new_page(),
            Block::Heading { level, inline } => {
                let size = match (*level).clamp(1, 6) {
                    1 => 20.0,
                    2 => 17.0,
                    3 => 14.5,
                    4 => 12.5,
                    _ => 11.5,
                };
                let text = inline_text(inline);
                if text.trim().is_empty() {
                    return;
                }
                self.gap(if *level <= 2 { 5.0 } else { 3.5 });
                for line in self.wrap_text(&text, size, width) {
                    let font = self.font_handle();
                    self.text_line(x, &line, size, ink(), font);
                }
                self.gap(2.0);
            }
            Block::Paragraph(inline) => {
                let segments = split_inline_flow(inline);
                if !segments.iter().any(FlowSegment::has_content) {
                    self.gap(2.0);
                    return;
                }
                self.gap(1.5);
                self.push_segments(segments, x, width, None);
                self.gap(1.5);
            }
            Block::Code { code, .. } => {
                let trimmed = code.trim_end_matches('\n');
                if trimmed.is_empty() {
                    return;
                }
                self.gap(2.0);
                let line_mm = self.code_pt() * MM_PER_PT + 1.6;
                for line in trimmed.split('\n') {
                    // 空行仍占底块高度，保持代码块视觉连续。
                    let display = if line.is_empty() { " " } else { line };
                    let code_pt = self.code_pt();
                    for piece in self.wrap_text(display, code_pt, width - 4.0) {
                        self.ensure_space(line_mm);
                        let top = self.cursor_mm;
                        self.fill_rect(x, top, width, line_mm, code_fill());
                        let font = self.font_handle();
                        self.text_line(x + 2.0, &piece, code_pt, ink(), font);
                        self.cursor_mm += 1.6;
                    }
                }
                self.gap(2.5);
            }
            Block::Mermaid(source) => {
                let png = crate::export::mermaid::render_svg(source)
                    .and_then(|svg| crate::export::mermaid::svg_to_png_bytes(&svg, 2.0));
                if let Some(png) = png {
                    self.gap(2.0);
                    if self.push_picture_bytes(&png, x, width) {
                        return;
                    }
                }
                // 渲染失败回退等宽源码，保证内容不丢失。
                self.push_block(
                    &Block::Code {
                        lang: Some("mermaid".to_string()),
                        code: source.clone(),
                    },
                    depth,
                );
            }
            Block::Math(math) => {
                let text = math.trim();
                if text.is_empty() {
                    return;
                }
                self.push_block(
                    &Block::Code {
                        lang: Some("math".to_string()),
                        code: text.to_string(),
                    },
                    depth,
                );
            }
            Block::Quote(inner) => {
                if inner.is_empty() {
                    return;
                }
                self.gap(2.0);
                let start_page = self.pages.len();
                let top = self.cursor_mm.max(self.style.margin_mm);
                self.push_blocks(inner, depth + 1);
                let bottom = self.cursor_mm;
                // 跨页时竖线只画当前页部分，避免坐标跨页错位。
                let bar_top = if self.pages.len() != start_page {
                    self.style.margin_mm
                } else {
                    top
                };
                if bottom > bar_top {
                    self.fill_rect(x - 3.0, bar_top, 1.0, bottom - bar_top, quote_bar());
                }
                self.gap(2.0);
            }
            Block::List {
                ordered,
                start,
                items,
            } => {
                self.gap(1.5);
                for (index, item) in items.iter().enumerate() {
                    let marker = list_marker(*ordered, start + index as u64, item.checked, depth);
                    let item_indent = 5.0;
                    let first = format!("{marker} ");
                    // 首行带编号/符号，其余行对齐到文本起始。
                    let mut first_line = true;
                    for block in &item.blocks {
                        match block {
                            Block::Paragraph(inline) => {
                                let segments = split_inline_flow(inline);
                                let prefix = if first_line {
                                    first_line = false;
                                    Some(first.as_str())
                                } else {
                                    None
                                };
                                let offset = item_indent;
                                self.push_segments(segments, x + offset, width - offset, prefix);
                            }
                            _ => self.push_block(block, depth + 1),
                        }
                    }
                    if first_line {
                        let font = self.font_handle();
                        let body_pt = self.body_pt();
                        self.text_line(x + item_indent, &first, body_pt, ink(), font);
                    }
                    self.gap(1.0);
                }
                self.gap(1.5);
            }
            Block::Table {
                headers,
                aligns,
                rows,
            } => self.push_table(headers, aligns, rows, x, width),
            Block::Rule => {
                self.gap(3.0);
                self.rule_line(x, width, grid_ink());
                self.gap(3.0);
            }
            Block::Html(raw) => {
                let text = raw.trim();
                if text.is_empty() {
                    return;
                }
                self.gap(1.5);
                for line in self.wrap_text(text, self.body_pt(), width) {
                    let font = self.font_handle();
                    self.text_line(x, &line, self.body_pt(), secondary_ink(), font);
                }
                self.gap(1.5);
            }
        }
    }

    /// 富文本行输出：行内拼成字符流后按宽度切行（单字体无真粗斜体，v1 统一样式）。
    fn push_rich_lines(
        &mut self,
        runs: &[(String, RunKind)],
        x_mm: f32,
        width_mm: f32,
        size_pt: f32,
        color: Color,
    ) {
        let full: String = runs.iter().map(|(text, _)| text.as_str()).collect();
        for line in self.wrap_text(&full, size_pt, width_mm) {
            let font = self.font_handle();
            self.text_line(x_mm, &line, size_pt, color.clone(), font);
        }
    }

    /// 段落内容装配：文本段走富文本行，图片段嵌图（失败回退占位文本）。
    ///
    /// `prefix` 为列表首段的编号/符号前缀，并入首个文本段。
    fn push_segments(
        &mut self,
        mut segments: Vec<FlowSegment>,
        x_mm: f32,
        width_mm: f32,
        prefix: Option<&str>,
    ) {
        if let Some(prefix) = prefix {
            let prefix_run = (prefix.to_string(), RunKind::Plain);
            match segments.first_mut() {
                Some(FlowSegment::Runs(runs)) => runs.insert(0, prefix_run),
                _ => segments.insert(0, FlowSegment::Runs(vec![prefix_run])),
            }
        }
        for segment in segments {
            match segment {
                FlowSegment::Runs(runs) => {
                    if runs.iter().all(|(text, _)| text.trim().is_empty()) {
                        continue;
                    }
                    self.push_rich_lines(&runs, x_mm, width_mm, self.body_pt(), ink());
                }
                FlowSegment::Image { alt, url } => {
                    if !self.push_picture(&url, x_mm, width_mm) {
                        let font = self.font_handle();
                        let body_pt = self.body_pt();
                        self.text_line(
                            x_mm,
                            &format!("[图片：{alt}]"),
                            body_pt,
                            secondary_ink(),
                            font,
                        );
                    }
                }
            }
        }
    }

    /// 嵌入一张图片：按版心宽等比缩放（小图不放大、超高钳到页高六成），
    /// 解码失败或文件缺失返回 `false` 由调用方回退占位。
    fn push_picture(&mut self, url: &str, x_mm: f32, width_mm: f32) -> bool {
        let Some(bytes) = super::image::load_image_bytes(url, self.base_dir.as_deref()) else {
            return false;
        };
        self.push_picture_bytes(&bytes, x_mm, width_mm)
    }

    /// 嵌入图片字节：文档图片与 Mermaid 渲染出的 PNG 共用同一套缩放与跨页逻辑。
    fn push_picture_bytes(&mut self, bytes: &[u8], x_mm: f32, width_mm: f32) -> bool {
        let Some(decoded) = super::image::decode_image(bytes) else {
            return false;
        };
        let (px_w, px_h) = (decoded.width(), decoded.height());
        // 96dpi 屏幕像素的自然毫米尺寸（区别于正文 pt 换算的 0.3528）。
        let natural_w_mm = px_w as f32 * 0.2646;
        let natural_h_mm = px_h as f32 * 0.2646;
        let max_h_mm = (self.bottom_mm() - self.style.margin_mm) * 0.6;
        let scale = (width_mm / natural_w_mm)
            .min(max_h_mm / natural_h_mm)
            .min(1.0);
        let w_mm = natural_w_mm * scale;
        let h_mm = natural_h_mm * scale;
        self.ensure_space(h_mm + 2.0);
        let top = self.cursor_mm;
        let raw = RawImage {
            pixels: RawImageData::U8(decoded.to_rgba8().into_raw()),
            width: px_w as usize,
            height: px_h as usize,
            data_format: RawImageFormat::RGBA8,
            tag: Vec::new(),
        };
        let id = self.doc.add_image(&raw);
        // dpi=72 时自动缩放把 1px 映射为 1pt，再按目标尺寸二次缩放。
        self.pages
            .last_mut()
            .expect("至少一页")
            .push(Op::UseXobject {
                id,
                transform: XObjectTransform {
                    translate_x: Some(Pt(x_mm * PT_PER_MM)),
                    translate_y: Some(Pt((PAGE_HEIGHT_MM - top - h_mm) * PT_PER_MM)),
                    dpi: Some(72.0),
                    scale_x: Some(w_mm * PT_PER_MM / px_w as f32),
                    scale_y: Some(h_mm * PT_PER_MM / px_h as f32),
                    ..Default::default()
                },
            });
        self.cursor_mm = top + h_mm + 2.0;
        true
    }

    /// 按宽度换行（返回至少一行；超长单词按字硬断）。
    fn wrap_text(&self, text: &str, size_pt: f32, width_mm: f32) -> Vec<String> {
        // 1pt ≈ 0.3528mm（与 `text_line` 的字号换算一致）。这里曾误用 0.2646
        // （那是 96dpi 下的 mm/px），把版心当成约 1.33 倍宽，正文会溢出右边距。
        let width_pt = width_mm * PT_PER_MM;
        let mut lines = Vec::new();
        // 保留原有显式换行，段内再按宽度折行。
        for paragraph in text.split('\n') {
            let mut current = String::new();
            let mut current_pt = 0.0f32;
            // 按“词（英文）/字（中文）”切分，中文字符独立成段保证任意处可断。
            for piece in split_wrap_units(paragraph) {
                let piece_pt = self.fonts.text_width_pt(&piece, size_pt);
                let breakable = current.is_empty()
                    || current.ends_with(' ')
                    || current.ends_with('\u{3000}')
                    || is_cjk_boundary(&piece);
                // 单元自身超出版心（如行首长 URL）时必须按字硬断：原先
                // `current.is_empty()` 分支会把这种超长词整段塞入且不折行，
                // 导致行首长 URL 溢出版心右缘。
                let needs_hard_break = piece_pt > width_pt
                    || (current_pt + piece_pt > width_pt && !current.is_empty() && !breakable);
                if needs_hard_break {
                    // 超长词：按字硬断。
                    for ch in piece.chars() {
                        let ch_string = ch.to_string();
                        let ch_pt = self.fonts.text_width_pt(&ch_string, size_pt);
                        if current_pt + ch_pt > width_pt && !current.is_empty() {
                            lines.push(std::mem::take(&mut current));
                            current_pt = 0.0;
                        }
                        current.push(ch);
                        current_pt += ch_pt;
                    }
                } else if current_pt + piece_pt <= width_pt || current.is_empty() {
                    current.push_str(&piece);
                    current_pt += piece_pt;
                } else if breakable {
                    lines.push(std::mem::take(&mut current));
                    // 行首空格不保留，避免缩进漂移。
                    let trimmed = piece.trim_start_matches([' ', '\u{3000}']);
                    current.push_str(trimmed);
                    current_pt = self.fonts.text_width_pt(trimmed, size_pt);
                }
            }
            lines.push(std::mem::take(&mut current));
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines
    }

    /// 表格装配：列宽按内容度量分配，行高按换行数取齐，超页逐行换页。
    fn push_table(
        &mut self,
        headers: &[Vec<Inline>],
        aligns: &[Align],
        rows: &[Vec<Vec<Inline>>],
        x_mm: f32,
        width_mm: f32,
    ) {
        let columns = headers.len().max(1);
        let size = self.small_pt();
        // 列宽：先按内容最大宽度占比分配，再钳到页内。
        // `text_width_pt` 返回 pt，乘 0.3528 得 mm（曾误用 0.2646，列宽整体偏小）。
        let mut natural = vec![10.0f32; columns];
        let cell_text = |cell: &[Inline]| inline_text(cell);
        for (index, head) in headers.iter().enumerate().take(columns) {
            natural[index] = natural[index]
                .max(self.fonts.text_width_pt(&cell_text(head), size) * MM_PER_PT + 4.0);
        }
        for row in rows {
            for (index, cell) in row.iter().enumerate().take(columns) {
                // 长单元格按 30 字估算自然宽，避免单列撑爆版心。
                let sample: String = cell_text(cell).chars().take(30).collect();
                natural[index] =
                    natural[index].max(self.fonts.text_width_pt(&sample, size) * MM_PER_PT + 4.0);
            }
        }
        let total: f32 = natural.iter().sum();
        let widths: Vec<f32> = natural
            .iter()
            .map(|width| (width / total * width_mm).clamp(12.0, width_mm / 2.0))
            .collect();
        // 按比例归一，保证恰好占满版心。
        let sum: f32 = widths.iter().sum();
        let widths: Vec<f32> = widths.iter().map(|width| width / sum * width_mm).collect();

        self.gap(2.5);
        let header_cells: Vec<String> = headers.iter().map(|cell| cell_text(cell)).collect();
        self.push_table_row(&header_cells, &widths, x_mm, size, true, aligns);
        for row in rows {
            let cells: Vec<String> = (0..columns)
                .map(|index| {
                    row.get(index)
                        .map(|cell| cell_text(cell))
                        .unwrap_or_default()
                })
                .collect();
            self.push_table_row(&cells, &widths, x_mm, size, false, aligns);
        }
        self.gap(2.5);
    }

    /// 单行表格输出（含表头底色与网格线）。
    fn push_table_row(
        &mut self,
        cells: &[String],
        widths: &[f32],
        x_mm: f32,
        size: f32,
        header: bool,
        aligns: &[Align],
    ) {
        let line_mm = size * MM_PER_PT + 3.2;
        // 每列先换行，行高取最大行数。
        let wrapped: Vec<Vec<String>> = cells
            .iter()
            .zip(widths.iter())
            .map(|(cell, width)| self.wrap_text(cell, size, *width - 3.0))
            .collect();
        let height_lines = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let row_mm = line_mm * height_lines as f32;
        self.ensure_space(row_mm + 1.0);
        let top = self.cursor_mm;
        if header {
            self.fill_rect(x_mm, top, widths.iter().sum(), row_mm, head_fill());
        }
        let font = self.font_handle();
        let color = ink();
        let mut x = x_mm;
        for (index, column) in wrapped.iter().enumerate() {
            let width = widths[index];
            for (line_index, line) in column.iter().enumerate() {
                let line_top = top + line_mm * line_index as f32;
                let y = Self::pdf_y_mm(line_top + size * MM_PER_PT * 0.8 + 1.6);
                // 对齐：居中/右对齐按行宽补偏移。
                let offset = match aligns.get(index).copied().unwrap_or(Align::None) {
                    Align::Center => {
                        (width - 3.0 - self.fonts.text_width_pt(line, size) * MM_PER_PT).max(0.0)
                            / 2.0
                    }
                    Align::Right => {
                        (width - 3.0 - self.fonts.text_width_pt(line, size) * MM_PER_PT).max(0.0)
                    }
                    _ => 0.0,
                };
                self.pages.last_mut().expect("至少一页").extend([
                    Op::StartTextSection,
                    Op::SetTextCursor {
                        pos: Point::new(Mm(x + 1.5 + offset), y),
                    },
                    Op::SetFont {
                        font: font.clone(),
                        size: Pt(size),
                    },
                    Op::SetLineHeight { lh: Pt(size) },
                    Op::SetFillColor { col: color.clone() },
                    Op::ShowText {
                        items: vec![TextItem::Text(line.clone())],
                    },
                    Op::EndTextSection,
                ]);
            }
            // 列竖线。
            let y_top = Self::pdf_y_mm(top);
            let y_bottom = Self::pdf_y_mm(top + row_mm);
            self.pages.last_mut().expect("至少一页").extend([
                Op::SetOutlineColor { col: grid_ink() },
                Op::DrawLine {
                    line: Line {
                        points: vec![
                            LinePoint {
                                p: Point::new(Mm(x + width), y_top),
                                bezier: false,
                            },
                            LinePoint {
                                p: Point::new(Mm(x + width), y_bottom),
                                bezier: false,
                            },
                        ],
                        is_closed: false,
                    },
                },
            ]);
            x += width;
        }
        // 行上下横线与左框线。
        let total_width: f32 = widths.iter().sum();
        self.rule_line_at(x_mm, top, total_width);
        self.rule_line_at(x_mm, top + row_mm, total_width);
        let y_top = Self::pdf_y_mm(top);
        let y_bottom = Self::pdf_y_mm(top + row_mm);
        self.pages.last_mut().expect("至少一页").extend([
            Op::SetOutlineColor { col: grid_ink() },
            Op::DrawLine {
                line: Line {
                    points: vec![
                        LinePoint {
                            p: Point::new(Mm(x_mm), y_top),
                            bezier: false,
                        },
                        LinePoint {
                            p: Point::new(Mm(x_mm), y_bottom),
                            bezier: false,
                        },
                    ],
                    is_closed: false,
                },
            },
        ]);
        self.cursor_mm = top + row_mm;
    }

    /// 在指定纵位置画表格横线（不推进光标）。
    fn rule_line_at(&mut self, x_mm: f32, top_mm: f32, width_mm: f32) {
        let y = Self::pdf_y_mm(top_mm);
        self.pages.last_mut().expect("至少一页").extend([
            Op::SetOutlineColor { col: grid_ink() },
            Op::DrawLine {
                line: Line {
                    points: vec![
                        LinePoint {
                            p: Point::new(Mm(x_mm), y),
                            bezier: false,
                        },
                        LinePoint {
                            p: Point::new(Mm(x_mm + width_mm), y),
                            bezier: false,
                        },
                    ],
                    is_closed: false,
                },
            },
        ]);
    }

    /// 为每一页追加页眉 / 页脚文本（页眉左对齐、页脚居中，落在边距内）。
    fn append_running_heads(&mut self) {
        if self.style.header.is_empty() && self.style.footer.is_empty() {
            return;
        }
        let header = self.style.header.clone();
        let footer = self.style.footer.clone();
        let size = self.small_pt();
        let margin = self.style.margin_mm;
        let font = self.font.clone();
        let header_ops = (!header.is_empty()).then(|| {
            Self::floating_text_ops(
                margin,
                margin / 2.0,
                &header,
                size,
                secondary_ink(),
                font.clone(),
            )
        });
        let footer_ops = (!footer.is_empty()).then(|| {
            let width_mm = self.fonts.text_width_pt(&footer, size) * MM_PER_PT;
            let x = ((PAGE_WIDTH_MM - width_mm) / 2.0).max(margin / 2.0);
            Self::floating_text_ops(
                x,
                PAGE_HEIGHT_MM - margin / 2.0,
                &footer,
                size,
                secondary_ink(),
                font,
            )
        });
        for page in &mut self.pages {
            if let Some(ops) = &header_ops {
                page.extend(ops.iter().cloned());
            }
            if let Some(ops) = &footer_ops {
                page.extend(ops.iter().cloned());
            }
        }
    }

    /// 不参与流式排版的固定位置文本操作（页眉 / 页脚）。
    fn floating_text_ops(
        x_mm: f32,
        from_top_mm: f32,
        text: &str,
        size_pt: f32,
        color: Color,
        font: PdfFontHandle,
    ) -> Vec<Op> {
        vec![
            Op::StartTextSection,
            Op::SetTextCursor {
                pos: Point::new(Mm(x_mm), Self::pdf_y_mm(from_top_mm)),
            },
            Op::SetFont {
                font,
                size: Pt(size_pt),
            },
            Op::SetFillColor { col: color },
            Op::ShowText {
                items: vec![TextItem::Text(text.to_string())],
            },
            Op::EndTextSection,
        ]
    }

    /// 落盘：逐页装配后保存（字体子集化由保存选项自动完成）。
    fn finish(mut self) -> anyhow::Result<Vec<u8>> {
        self.append_running_heads();
        let pages: Vec<PdfPage> = self
            .pages
            .into_iter()
            .map(|ops| PdfPage::new(Mm(PAGE_WIDTH_MM), Mm(PAGE_HEIGHT_MM), ops))
            .collect();
        if pages.is_empty() {
            return Err(anyhow!("文档为空，无法生成 PDF"));
        }
        Ok(self
            .doc
            .with_pages(pages)
            .save(&PdfSaveOptions::default(), &mut Vec::new()))
    }
}

/// 行内展平：嵌套样式拍平为（文本，种类）序列（PDF 单字体无真粗斜体，种类仅保留代码底色区分）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunKind {
    Plain,
    Code,
}

/// 段落内容片段：连续文本游程或一张图片（图片打断文本流独立成段）。
enum FlowSegment {
    Runs(Vec<(String, RunKind)>),
    Image { alt: String, url: String },
}

impl FlowSegment {
    /// 是否有可见内容（空白文本段跳过，图片段恒有内容）。
    fn has_content(&self) -> bool {
        match self {
            Self::Runs(runs) => runs.iter().any(|(text, _)| !text.trim().is_empty()),
            Self::Image { .. } => true,
        }
    }
}

/// 行内树切分为文本/图片片段序列（样式嵌套拍平，图片保留目标地址）。
fn split_inline_flow(inline: &[Inline]) -> Vec<FlowSegment> {
    fn walk(
        inline: &[Inline],
        parent: RunKind,
        runs: &mut Vec<(String, RunKind)>,
        segments: &mut Vec<FlowSegment>,
    ) {
        for node in inline {
            match node {
                Inline::Text(text) => push_run(runs, text.clone(), parent),
                Inline::Strong(inner) | Inline::Emphasis(inner) | Inline::Strike(inner) => {
                    walk(inner, parent, runs, segments);
                }
                Inline::Code(code) => push_run(runs, code.clone(), RunKind::Code),
                Inline::Math(math) => push_run(runs, math.clone(), RunKind::Code),
                Inline::Link { label, .. } => push_run(runs, label.clone(), parent),
                Inline::Image { alt, url } => {
                    if !runs.is_empty() {
                        segments.push(FlowSegment::Runs(std::mem::take(runs)));
                    }
                    segments.push(FlowSegment::Image {
                        alt: alt.clone(),
                        url: url.clone(),
                    });
                }
                Inline::FootnoteRef(label) => push_run(runs, format!("[^{label}]"), parent),
                Inline::Break => push_run(runs, "\n".to_string(), parent),
            }
        }
    }

    let mut segments = Vec::new();
    let mut runs = Vec::new();
    walk(inline, RunKind::Plain, &mut runs, &mut segments);
    if !runs.is_empty() {
        segments.push(FlowSegment::Runs(runs));
    }
    segments
}

/// 合并相邻同类游程，避免碎片化换行计算。
fn push_run(runs: &mut Vec<(String, RunKind)>, text: String, kind: RunKind) {
    if text.is_empty() {
        return;
    }
    if let Some((last, last_kind)) = runs.last_mut()
        && *last_kind == kind
    {
        last.push_str(&text);
        return;
    }
    runs.push((text, kind));
}

/// 列表标记：有序用序号，无序按层级轮换符号，任务列表用 ASCII 勾选框（缺字安全）。
fn list_marker(ordered: bool, number: u64, checked: Option<bool>, depth: u32) -> String {
    if let Some(checked) = checked {
        return if checked {
            "[x]".to_string()
        } else {
            "[ ]".to_string()
        };
    }
    if ordered {
        return format!("{number}.");
    }
    match depth % 3 {
        0 => "•".to_string(),
        1 => "◦".to_string(),
        _ => "▪".to_string(),
    }
}

/// 换行切分单元：中文逐字、英文数字按词、空格独立成段。
fn split_wrap_units(text: &str) -> Vec<String> {
    let mut units = Vec::new();
    let mut word = String::new();
    for ch in text.chars() {
        // 空白与中文字符独立成段：前者保留为空白段，后者保证任意处可断。
        if ch == ' ' || ch == '\u{3000}' || ch == '\t' || is_cjk_char(ch) {
            if !word.is_empty() {
                units.push(std::mem::take(&mut word));
            }
            units.push(ch.to_string());
        } else {
            word.push(ch);
        }
    }
    if !word.is_empty() {
        units.push(word);
    }
    units
}

/// 是否中文字符（含全角标点与假名）。
fn is_cjk_char(ch: char) -> bool {
    matches!(ch,
        '\u{2E80}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{2A6DF}'
        | '\u{FF00}'..='\u{FFEF}')
}

/// 切分单元是否适合作为断行点（中文字符或空白起首）。
fn is_cjk_boundary(piece: &str) -> bool {
    piece.chars().next().is_some_and(is_cjk_char)
}

#[cfg(test)]
mod tests {
    use super::{
        CJK_FONT_PARSES, Fonts, Layout, MM_PER_PT, PT_PER_MM, PdfStyle, contains_cjk, is_cjk_char,
        list_marker, render_pdf_bytes, split_wrap_units,
    };
    use crate::export::{ExportOptions, parse_blocks};
    use printpdf::{BuiltinFont, PdfFontHandle};
    use std::sync::Arc;

    /// 测试选项构造。
    fn test_options() -> ExportOptions {
        ExportOptions {
            title: "测试文档".to_string(),
            include_toc: true,
            base_dir: None,
        }
    }

    #[test]
    fn pdf_bytes_start_with_pdf_header() {
        let bytes = render_pdf_bytes("# 你好\n\n世界 Hello\n", &test_options()).expect("渲染成功");
        assert!(bytes.starts_with(b"%PDF"), "前八字节：{:?}", &bytes[..8]);
        assert!(bytes.len() > 1000, "含子集字体应大于 1KB：{}", bytes.len());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn wsl_linux_cjk_candidates_cover_windows_fonts_and_noto_sc() {
        let candidates = super::desktop_linux_cjk_candidates();
        let paths: Vec<&str> = candidates.iter().map(|(path, _)| path.as_str()).collect();
        assert!(paths.contains(&"/mnt/c/Windows/Fonts/msyh.ttc"));
        assert!(paths.contains(&"/mnt/c/Windows/Fonts/simhei.ttf"));
        assert!(
            paths.contains(&"/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
            "Noto CJK 字体集合应在候选表中"
        );
        let noto_sc_index = candidates
            .iter()
            .find(|(path, _)| path == "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc")
            .map(|(_, index)| *index);
        assert_eq!(noto_sc_index, Some(2), "Noto CJK 简体中文面应在下标 2");
    }

    #[test]
    fn cjk_font_is_parsed_once_across_exports() {
        use std::sync::atomic::Ordering;

        // 先导出一份含中文的文档把解析结果写进进程级缓存（别的测试也可能已预热）。
        render_pdf_bytes("# 预热\n\n中文段落。\n", &test_options()).expect("预热导出成功");

        // 缓存已预热后再统计：后续导出不应新增任何探测/解析。
        let before = CJK_FONT_PARSES.load(Ordering::Relaxed);
        render_pdf_bytes("# 第一次\n\n中文段落。\n", &test_options()).expect("首次导出成功");
        render_pdf_bytes("# 第二次\n\n中文段落。\n", &test_options()).expect("再次导出成功");
        assert_eq!(
            CJK_FONT_PARSES.load(Ordering::Relaxed) - before,
            0,
            "缓存预热后连续导出不应重复解析字体"
        );

        // 两次导出拿到同一份解析结果（Arc 指向同一分配）。
        let first = Fonts::load("中文").expect("字体可用");
        let second = Fonts::load("中文").expect("字体可用");
        if let (Some(a), Some(b)) = (first.parsed, second.parsed) {
            assert!(Arc::ptr_eq(&a, &b), "应共享同一份字体解析结果");
        }
    }

    #[test]
    fn pdf_renders_full_document_structure() {
        let markdown = "# 一级\n\n## 二级\n\n正文**加粗**与`代码`。\n\n- 甲\n- [x] 乙\n\n1. 有序一\n2. 有序二\n\n> 引用块\n\n| 甲 | 乙 |\n| --- | --- |\n| 1 | 2 |\n\n```rust\nlet x = 1;\n```\n\n---\n\n$$x^2$$\n";
        let bytes = render_pdf_bytes(markdown, &test_options()).expect("渲染成功");
        assert!(bytes.starts_with(b"%PDF"));
        // 子集化后仍应保持小体积（全量嵌入约数 MB）。
        assert!(bytes.len() < 600_000, "子集化失效？体积：{}", bytes.len());
    }

    #[test]
    fn pdf_without_toc_and_ascii_only_renders() {
        let options = ExportOptions {
            title: "plain".to_string(),
            include_toc: false,
            base_dir: None,
        };
        let bytes = render_pdf_bytes("Hello *world*.\n\n- a\n- b\n", &options).expect("渲染成功");
        assert!(bytes.starts_with(b"%PDF"));
    }

    #[test]
    fn cjk_detection_covers_punctuation_and_kana() {
        assert!(contains_cjk("，。！"));
        assert!(contains_cjk("あア"));
        assert!(contains_cjk("中文"));
        assert!(!contains_cjk("Hello, world! 123"));
        assert!(is_cjk_char('中'));
        assert!(!is_cjk_char('A'));
    }

    #[test]
    fn wrap_units_split_cjk_by_char_and_latin_by_word() {
        assert_eq!(
            split_wrap_units("中文ab cd"),
            vec!["中", "文", "ab", " ", "cd"]
        );
        assert_eq!(split_wrap_units("a  b"), vec!["a", " ", " ", "b"]);
    }

    #[test]
    fn wrap_text_uses_point_based_content_width() {
        // 用确定性的假字体（parsed=None，每个字宽 = size_pt）验证换行是按 pt
        // 换算版心宽度。此处曾误用 0.2646（96dpi 的 mm/px），每行会多容纳约
        // 1.33 倍字符，导致正文溢出右边距。
        let fonts = Fonts {
            parsed: None,
            units_per_em: 1000.0,
            space_width_units: 1000.0,
        };
        let mut doc = printpdf::PdfDocument::new("wrap-test");
        let layout = Layout::new(
            &fonts,
            PdfFontHandle::Builtin(BuiltinFont::Helvetica),
            &mut doc,
            None,
            PdfStyle::default(),
        );
        let lines = layout.wrap_text(&"中".repeat(30), 10.0, 25.0);
        // 25mm × 2.8346 ≈ 70.87pt，单字 10pt → 每行 7 字。
        assert_eq!(lines[0].chars().count(), 7, "首行字数错误：{lines:?}");
        assert!(lines.iter().all(|line| line.chars().count() <= 7));
    }

    #[test]
    fn wrap_text_breaks_leading_long_url_within_content_width() {
        // 行首超长 URL（单个无空格词）必须按字硬断，不能整段塞入导致溢出版心。
        let fonts = Fonts {
            parsed: None,
            units_per_em: 1000.0,
            space_width_units: 1000.0,
        };
        let mut doc = printpdf::PdfDocument::new("wrap-url-test");
        let layout = Layout::new(
            &fonts,
            PdfFontHandle::Builtin(BuiltinFont::Helvetica),
            &mut doc,
            None,
            PdfStyle::default(),
        );
        let url = format!("https://example.com/{}", "a".repeat(40));
        let lines = layout.wrap_text(&url, 10.0, 25.0);
        // 假字体每字 10pt、版心约 70.87pt → 每行最多 7 字符。
        assert!(lines.len() > 1, "长 URL 应折行：{lines:?}");
        assert!(
            lines.iter().all(|line| line.chars().count() <= 7),
            "每行不得超出版心：{lines:?}"
        );
        assert_eq!(lines.concat(), url, "折行不应丢字符");
    }

    #[test]
    fn millimetre_point_constants_match_72pt_per_inch() {
        // 1 英寸 = 25.4mm = 72pt；锁定常量，防止再次混入 0.2646。
        assert!((25.4 / MM_PER_PT - 72.0).abs() < 0.01);
        assert!((72.0 / PT_PER_MM - 25.4).abs() < 0.01);
    }

    #[test]
    fn list_markers_match_depth_and_task_state() {
        assert_eq!(list_marker(true, 3, None, 0), "3.");
        assert_eq!(list_marker(false, 1, None, 0), "•");
        assert_eq!(list_marker(false, 1, None, 1), "◦");
        assert_eq!(list_marker(false, 1, Some(true), 0), "[x]");
        assert_eq!(list_marker(false, 1, Some(false), 0), "[ ]");
    }

    #[test]
    fn pdf_embeds_local_image_as_xobject() {
        let root = std::env::temp_dir().join(format!("rumark-pdf-img-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let fixture = image::RgbaImage::from_pixel(6, 4, image::Rgba([30, 120, 200, 255]));
        fixture
            .save(root.join("pic.png"))
            .expect("write fixture png");

        let options = ExportOptions {
            title: "嵌图".to_string(),
            include_toc: false,
            base_dir: Some(root.clone()),
        };
        let markdown = "前文\n\n![图](./pic.png)\n\n后文\n\n- 列表项\n\n  ![列表图](./pic.png)\n";
        let bytes = render_pdf_bytes(markdown, &options).expect("渲染成功");
        assert!(bytes.starts_with(b"%PDF"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Subtype/Image"), "应含图片 XObject");
        assert!(text.contains("/XObject"), "应注册 XObject 资源");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pdf_renders_mermaid_as_image_not_source() {
        let options = ExportOptions {
            title: "mermaid".to_string(),
            include_toc: false,
            base_dir: None,
        };
        let bytes = render_pdf_bytes("```mermaid\nflowchart TD\n  A --> B\n```\n", &options)
            .expect("渲染成功");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Subtype/Image"), "应含图片 XObject");
        assert!(!text.contains("flowchart TD"), "源码不应写进 PDF：{text}");
    }

    #[test]
    fn pdf_missing_image_falls_back_without_error() {
        let bytes = render_pdf_bytes("![缺图](./missing.png)", &test_options()).expect("渲染成功");
        assert!(bytes.starts_with(b"%PDF"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("/Subtype/Image"), "缺图不应产生图片对象");
    }

    #[test]
    fn pdf_renders_repo_regression_fixture() {
        // docs/render-sample.md 为手动渲染回归夹具（含 CommonMark + GFM 边界用例），
        // 导出同样全量走一遍，保证解析器无 panic、无内容丢失级错误。
        let markdown = include_str!("../../docs/render-sample.md");
        let bytes = render_pdf_bytes(markdown, &test_options()).expect("渲染成功");
        assert!(bytes.starts_with(b"%PDF"));
        assert!(bytes.len() < 2_000_000, "子集化失效？体积：{}", bytes.len());
    }

    #[test]
    fn android_candidates_pick_simplified_chinese_collection_face() {
        let candidates = super::android_cjk_candidates();
        let main = candidates
            .iter()
            .find(|(path, _)| path == "/system/fonts/NotoSansCJK-Regular.ttc")
            .expect("应包含 AOSP 中文字体集合");
        // AOSP NotoSansCJK 集合顺序为 JP/KR/SC/TC，简体中文面在下标 2。
        assert_eq!(main.1, 2);
        assert!(
            candidates.iter().any(|(path, index)| path
                == "/system/fonts/DroidSansFallbackFull.ttf"
                && *index == 0),
            "旧设备应回退 DroidSansFallback"
        );
    }

    #[test]
    fn pdf_style_sanitizes_bounds_and_margins_drive_content_width() {
        let style = PdfStyle {
            margin_mm: f32::NAN,
            font_size_pt: 99.0,
            header: "  页眉  ".into(),
            footer: "页脚".into(),
        }
        .sanitized();
        assert_eq!(style.margin_mm, crate::config::PDF_MARGIN_DEFAULT);
        assert_eq!(style.font_size_pt, crate::config::PDF_FONT_SIZE_MAX);
        assert_eq!(style.header, "页眉");

        let fonts = Fonts::load("Hello").expect("字体可用");
        let mut doc = printpdf::PdfDocument::new("t");
        let wide = Layout::new(
            &fonts,
            PdfFontHandle::Builtin(BuiltinFont::Helvetica),
            &mut doc,
            None,
            PdfStyle {
                margin_mm: 30.0,
                ..PdfStyle::default()
            },
        );
        assert!((wide.content_width_mm() - 150.0).abs() < 0.01);
        assert!((wide.bottom_mm() - 267.0).abs() < 0.01);
    }

    #[test]
    fn pdf_running_heads_are_written_on_every_page() {
        use printpdf::{Op, TextItem};

        let fonts = Fonts::load("Hello").expect("字体可用");
        let mut doc = printpdf::PdfDocument::new("t");
        let style = PdfStyle {
            header: "页眉".into(),
            footer: "页脚".into(),
            ..PdfStyle::default()
        };
        let mut layout = Layout::new(
            &fonts,
            PdfFontHandle::Builtin(BuiltinFont::Helvetica),
            &mut doc,
            None,
            style,
        );
        layout.text_line(
            20.0,
            "正文",
            10.0,
            super::ink(),
            PdfFontHandle::Builtin(BuiltinFont::Helvetica),
        );
        layout.new_page();
        layout.append_running_heads();
        for page in &layout.pages {
            let shown: Vec<String> = page
                .iter()
                .filter_map(|op| match op {
                    Op::ShowText { items } => Some(
                        items
                            .iter()
                            .map(|item| match item {
                                TextItem::Text(text) => text.clone(),
                                _ => String::new(),
                            })
                            .collect::<String>(),
                    ),
                    _ => None,
                })
                .collect();
            assert!(shown.iter().any(|text| text == "页眉"), "{shown:?}");
            assert!(shown.iter().any(|text| text == "页脚"), "{shown:?}");
        }
        assert_eq!(layout.pages.len(), 2);
    }

    #[test]
    fn font_measures_cjk_wider_than_latin() {
        let fonts = Fonts::load("中文测试 Hello").expect("系统或内嵌字体可用");
        let cjk = fonts.text_width_pt("中", 10.0);
        let latin = fonts.text_width_pt("A", 10.0);
        assert!(cjk > 0.0 && latin > 0.0);
        assert!(cjk > latin, "中文宽度 {cjk} 应大于英文 {latin}");
        // 换行在窄版心下必须切分中文长串。
        let blocks = parse_blocks("中".repeat(200).as_str());
        assert!(!blocks.is_empty());
    }
}
