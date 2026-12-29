//! Mermaid 导出的图形生成：HTML 内嵌 SVG，PDF / DOCX / EPUB 内嵌 SVG 栅格化后的 PNG。
//!
//! 渲染失败（源码不受支持、语法错误、栅格化失败）一律返回 `None`，由调用方
//! 退回等宽源码文本，保证内容不因单张图中断整份导出。

use base64::Engine as _;

/// 把 Mermaid 源码渲染为导出用 SVG（明确像素尺寸）。
#[cfg(feature = "mermaid-render")]
pub(crate) fn render_svg(source: &str) -> Option<String> {
    crate::components::mermaid::render_mermaid_svg_for_export(source)
        .ok()
        .filter(|svg| svg.contains("<svg"))
}

/// 未启用 `mermaid-render` 时（纯 TUI）返回 `None`：调用方回退为源码文本。
#[cfg(not(feature = "mermaid-render"))]
pub(crate) fn render_svg(_source: &str) -> Option<String> {
    None
}

/// 把 SVG 编码为可直接放进 `<img src>` 的 data URI。
pub(crate) fn svg_data_uri(svg: &str) -> String {
    format!(
        "data:image/svg+xml;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(svg.as_bytes())
    )
}

/// 构建导出栅格化专用的字体库（进程内缓存一次）。
///
/// 桌面 / macOS 通常通过 `load_system_fonts()` 即可拿到系统字体，但精简 Linux
/// 与 WSL 下可能只有拉丁字体，Mermaid 中文标签会变成 □ 方块；Android 的
/// `fontdb` 不扫描 `/system/fonts`，必须显式加载系统 CJK 字体，否则 PDF /
/// DOCX / EPUB 里的 Mermaid 图只剩图形、标签文字全空。各平台都显式补充 CJK
/// 候选（含 WSL 挂载的 `/mnt/c/Windows/Fonts`）。
///
/// Android 侧与屏幕 SVG 渲染（`AndroidSvgFontAssetSource`）保持同一加载方式：
/// `std::fs::read` 后 `load_font_data`，避免 `load_font_file` 的 mmap / TTC
/// 路径差异导致导出字体库为空或家族名不匹配。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
fn build_export_font_db() -> usvg::fontdb::Database {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    #[cfg(target_os = "android")]
    {
        for path in crate::svg_fonts::ANDROID_SVG_FONT_CANDIDATES {
            if let Ok(data) = std::fs::read(path)
                && !data.is_empty()
            {
                db.load_font_data(data);
            }
        }
        // usvg 默认 generic family 指向 Windows/Mac 字体名；映射到已加载的
        // CJK 字体，保证 `sans-serif` 等声明在 Android 上也能命中。
        if let Some(family) = preferred_font_family(&db) {
            db.set_sans_serif_family(family.clone());
            db.set_serif_family(family.clone());
            db.set_monospace_family(family.clone());
            db.set_cursive_family(family.clone());
            db.set_fantasy_family(family);
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        // 精简 Linux / WSL 下 `load_system_fonts()` 可能只有拉丁字体，中文会
        // 渲染成 □ 方块；显式加载系统 CJK 字体（含 WSL 挂载的 Windows 字体）。
        for path in crate::svg_fonts::DESKTOP_CJK_FONT_CANDIDATES {
            if let Ok(data) = std::fs::read(path)
                && !data.is_empty()
            {
                db.load_font_data(data);
            }
        }
        // 自定义挂载点或非标准字体路径可通过环境变量补充。
        if let Ok(path) = std::env::var("RUMARK_CJK_FONT")
            && let Ok(data) = std::fs::read(&path)
            && !data.is_empty()
        {
            db.load_font_data(data);
        }
        if let Some(family) = preferred_font_family(&db) {
            db.set_sans_serif_family(family.clone());
            db.set_serif_family(family.clone());
            db.set_monospace_family(family.clone());
            db.set_cursive_family(family.clone());
            db.set_fantasy_family(family);
        }
    }
    db
}

/// 判断字体家族名是否为常见 CJK 字体（用于优先选用能覆盖中文的字体）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
fn is_cjk_family_name(name: &str) -> bool {
    [
        "CJK SC",
        "Sans SC",
        "YaHei",
        "Hei",
        "PingFang",
        "Deng",
        "WenQuanYi",
        "SimSun",
    ]
    .iter()
    .any(|keyword| name.contains(keyword))
}

/// 从字体库中挑一个适合作为默认 / generic 映射的家族名。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
fn preferred_font_family(db: &usvg::fontdb::Database) -> Option<String> {
    let face = db
        .faces()
        .find(|face| {
            face.families
                .iter()
                .any(|(name, _)| is_cjk_family_name(name))
        })
        .or_else(|| db.faces().next())?;
    face.families
        .iter()
        .find(|(_, lang)| *lang == usvg::fontdb::Language::English_UnitedStates)
        .or_else(|| face.families.first())
        .map(|(name, _)| name.clone())
}

/// 与 rgpui 屏幕 SVG 渲染器一致的字体选择器：声明的家族名都不命中时兜底到
/// 字体库中任一可用字体，避免 Android / 无 fontconfig 环境下整张图的 `<text>`
/// 被静默丢弃（只剩图形没有文字）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
fn export_font_resolver() -> usvg::FontResolver<'static> {
    let select_font = usvg::FontResolver::default_font_selector();
    usvg::FontResolver {
        select_font: Box::new(move |font, db| {
            select_font(font, db).or_else(|| db.faces().next().map(|face| face.id))
        }),
        select_fallback: usvg::FontResolver::default_fallback_selector(),
    }
}

/// 用给定字体库把 SVG 栅格化为 PNG 字节（PDF / DOCX / EPUB 嵌图用）。
///
/// 尺寸设上限，避免异常 SVG 撑爆导出内存。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
fn rasterize_svg_with_font_db(
    svg: &str,
    scale: f32,
    fontdb: &std::sync::Arc<usvg::fontdb::Database>,
) -> Option<Vec<u8>> {
    let options = usvg::Options {
        fontdb: fontdb.clone(),
        font_family: preferred_font_family(fontdb).unwrap_or_else(|| "Times New Roman".to_string()),
        font_resolver: export_font_resolver(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(svg.as_bytes(), &options).ok()?;
    let size = tree.size();
    let scale = scale.max(0.1);
    let width = (size.width() * scale).ceil() as u32;
    let height = (size.height() * scale).ceil() as u32;
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return None;
    }

    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap.encode_png().ok()
}

/// 把 SVG 栅格化为 PNG 字节（PDF / DOCX / EPUB 嵌图用）。
///
/// 字体库按进程缓存一次：usvg 默认不带任何字体，不加载系统字体的话中文标签
/// 会渲染成空白。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
pub(crate) fn svg_to_png_bytes(svg: &str, scale: f32) -> Option<Vec<u8>> {
    use std::sync::{Arc, OnceLock};

    static FONT_DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fontdb = FONT_DB.get_or_init(|| Arc::new(build_export_font_db()));
    rasterize_svg_with_font_db(svg, scale, fontdb)
}

#[cfg(all(test, feature = "mermaid-render"))]
mod tests {
    use base64::Engine as _;

    use super::{render_svg, svg_data_uri};

    #[test]
    fn mermaid_source_renders_to_sized_svg() {
        let svg = render_svg("flowchart TD\n  A --> B\n").expect("支持的图应渲染成功");
        assert!(svg.contains("<svg"), "svg: {svg}");
        assert!(svg.contains("xmlns=\"http://www.w3.org/2000/svg\""));
        // 导出用 SVG 必须是明确像素尺寸，不能留 `width="100%"`。
        assert!(!svg.contains("width=\"100%\""), "svg: {svg}");
        assert!(svg.contains("width=\""), "svg: {svg}");
        assert!(svg.contains("height=\""), "svg: {svg}");
    }

    #[test]
    fn unsupported_source_returns_none() {
        assert!(render_svg("这不是图表源码").is_none());
        assert!(render_svg("").is_none());
    }

    #[cfg(any(
        feature = "export-pdf",
        feature = "export-docx",
        feature = "export-epub"
    ))]
    #[test]
    fn cjk_family_preferences_match_common_fonts() {
        assert!(super::is_cjk_family_name("Microsoft YaHei"));
        assert!(super::is_cjk_family_name("Noto Sans CJK SC"));
        assert!(super::is_cjk_family_name("Noto Sans SC"));
        assert!(super::is_cjk_family_name("PingFang SC"));
        assert!(super::is_cjk_family_name("WenQuanYi Zen Hei"));
        assert!(super::is_cjk_family_name("DengXian"));
        assert!(!super::is_cjk_family_name("DejaVu Sans"));
        assert!(!super::is_cjk_family_name("Arial"));
    }

    #[test]
    fn svg_data_uri_is_base64_encoded() {
        let uri = svg_data_uri("<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
        assert!(uri.starts_with("data:image/svg+xml;base64,"));
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(uri.strip_prefix("data:image/svg+xml;base64,").unwrap())
            .expect("合法 base64");
        assert!(String::from_utf8_lossy(&decoded).contains("<svg"));
    }

    #[cfg(any(feature = "export-pdf", feature = "export-docx"))]
    #[test]
    fn svg_rasterizes_to_png() {
        let svg = render_svg("flowchart TD\n  A --> B\n").expect("渲染成功");
        let png = super::svg_to_png_bytes(&svg, 2.0).expect("栅格化成功");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "应为 PNG");
        let decoded = image::load_from_memory(&png).expect("PNG 可解码");
        assert!(decoded.width() > 100 && decoded.height() > 50, "尺寸异常");
        let rgba = decoded.to_rgba8();
        let background = rgba.get_pixel(0, 0).0;
        assert!(
            rgba.pixels().any(|pixel| pixel.0 != background),
            "图中应有图形内容"
        );
    }

    /// Android 上字体家族名常与 Mermaid SVG 声明不一致，此时 usvg 默认选择器
    /// 会找不到字体并静默丢弃所有 `<text>`；兜底选择器必须仍能画出文字。
    #[cfg(any(feature = "export-pdf", feature = "export-docx"))]
    #[test]
    fn svg_text_renders_when_declared_font_family_is_unavailable() {
        use std::sync::Arc;

        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        assert!(!db.faces().next().is_none(), "测试机应至少有一个系统字体");
        // 模拟 Android：generic family 未映射到已加载字体。
        let missing = "__rumark_missing_sans__";
        db.set_sans_serif_family(missing);
        db.set_serif_family(missing);
        db.set_monospace_family(missing);
        db.set_cursive_family(missing);
        db.set_fantasy_family(missing);
        let db = Arc::new(db);
        // 声明的家族名必须确保本机字体库里不存在（CI 装了 fonts-noto-cjk，
        // 写 "Noto Sans CJK SC" 会命中真实字体，对照组就失去意义）。
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="40"><text x="8" y="28" font-family="__rumark_missing_declared__,__rumark_missing_font__,sans-serif" font-size="16" fill="#000000">中文 ABC</text></svg>"##;

        // 默认 usvg 选项在家族名全不命中时会丢掉文字，作为对照确认测试有效。
        let default_options = usvg::Options {
            fontdb: db.clone(),
            ..Default::default()
        };
        let default_png = {
            let tree = usvg::Tree::from_data(svg.as_bytes(), &default_options).expect("SVG 可解析");
            let mut pixmap = resvg::tiny_skia::Pixmap::new(160, 40).expect("pixmap");
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::identity(),
                &mut pixmap.as_mut(),
            );
            pixmap.encode_png().expect("PNG")
        };
        let default_rgba = image::load_from_memory(&default_png)
            .expect("PNG 可解码")
            .to_rgba8();
        assert!(
            default_rgba.pixels().all(|pixel| pixel.0[3] == 0),
            "对照组应因字体缺失而没有文字像素"
        );

        let png = super::rasterize_svg_with_font_db(svg, 1.0, &db).expect("栅格化成功");
        let rgba = image::load_from_memory(&png)
            .expect("PNG 可解码")
            .to_rgba8();
        assert!(
            rgba.pixels().any(|pixel| pixel.0[3] > 0),
            "兜底字体选择器应渲染出文字像素"
        );
    }
}
