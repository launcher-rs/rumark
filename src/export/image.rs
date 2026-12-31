//! 导出嵌图的来源解析与字节加载（HTML/PDF/DOCX 共用）。
//!
//! 图片来源与编辑器渲染一致：`data:` 内嵌 URI、相对/绝对本地路径、
//! 远程 HTTP(S) 地址。加载失败一律返回 `None`，由各格式回退替代文本占位，
//! 不让单张坏图中断整份导出。

use std::path::{Path, PathBuf};

/// 单张图片字节上限（与远程图片加载同限，防止异常文件撑爆内存）。
pub(crate) const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// 把图片目标解析为本地文件路径（与编辑器共用 WSL 盘符 / `file://` / 百分号解码规则）。
pub(crate) fn resolve_local_path(url: &str, base_dir: Option<&Path>) -> PathBuf {
    crate::components::markdown::image::resolve_local_image_path(url, base_dir)
}

/// 读取本地图片字节（远程与 `data:` 来源返回 `None`，超限同样拒绝）。
///
/// 先读元数据判断文件类型与大小，再决定是否读入内存：Markdown 里
/// `![视频](clip.mp4)` 这类指向本地音视频/超大文件的图片语法会走到这里，
/// 若先 `fs::read` 再判断体积，几百 MB 的视频会在复制排版时直接撑爆内存。
pub(crate) fn load_local_image_bytes(url: &str, base_dir: Option<&Path>) -> Option<Vec<u8>> {
    if url.starts_with("data:") || crate::net::is_remote_image_source(url) {
        return None;
    }
    let path = resolve_local_path(url, base_dir);
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let size = usize::try_from(metadata.len()).ok()?;
    if size == 0 || size > MAX_IMAGE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    Some(bytes)
}

/// 按任意来源加载图片字节（内嵌 URI 解码 / 本地读盘 / 远程同步抓取）。
///
/// 远程抓取是阻塞调用，仅供后台导出线程使用。
#[cfg(any(feature = "export-pdf", feature = "export-docx"))]
pub(crate) fn load_image_bytes(url: &str, base_dir: Option<&Path>) -> Option<Vec<u8>> {
    if url.starts_with("data:") {
        let (format, bytes) = crate::components::markdown::image::parse_embedded_data_uri(url)?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return None;
        }
        // PDF / DOCX 只接受位图：内嵌 SVG（如 docs/image-sample.md 的示例）
        // 先经导出字体库栅格化为 PNG，文字标签才不会在导出图里消失。
        if format == rgpui::ImageFormat::Svg {
            let svg = std::str::from_utf8(&bytes).ok()?;
            return super::mermaid::svg_to_png_bytes(svg, 2.0);
        }
        return Some(bytes);
    }
    if crate::net::is_remote_image_source(url) {
        return crate::net::fetch_image_bytes_blocking(url).ok();
    }
    load_local_image_bytes(url, base_dir)
}

/// 解码图片并在长边超限时等比缩小（控制导出产物体积；失败返回 `None`）。
#[cfg(any(feature = "export-pdf", feature = "export-docx"))]
pub(crate) fn decode_image(bytes: &[u8]) -> Option<image::DynamicImage> {
    /// 解码后长边上限：约 240dpi 打印质量足够，再大只会膨胀产物体积。
    const MAX_DIMENSION: u32 = 2000;

    let decoded = image::load_from_memory(bytes).ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }
    let longest = width.max(height);
    if longest <= MAX_DIMENSION {
        return Some(decoded);
    }
    let scale = MAX_DIMENSION as f64 / longest as f64;
    let target_w = ((width as f64 * scale) as u32).max(1);
    let target_h = ((height as f64 * scale) as u32).max(1);
    Some(decoded.resize(target_w, target_h, image::imageops::FilterType::Triangle))
}

#[cfg(test)]
mod tests {
    use super::{load_local_image_bytes, resolve_local_path};

    #[test]
    fn resolve_local_path_joins_relative_and_keeps_absolute() {
        // 绝对路径写法随平台不同：Windows 盘符路径在 Unix 下不算绝对路径。
        let (base, absolute) = if cfg!(windows) {
            ("D:/docs", "D:/other/pic.png")
        } else {
            ("/tmp/docs", "/tmp/other/pic.png")
        };
        let base = std::path::Path::new(base);
        assert_eq!(
            resolve_local_path("assets/pic.png", Some(base)),
            base.join("assets/pic.png")
        );
        assert_eq!(
            resolve_local_path(absolute, Some(base)),
            std::path::Path::new(absolute)
        );
    }

    #[test]
    fn local_loader_skips_remote_and_data_sources() {
        assert!(load_local_image_bytes("https://example.com/a.png", None).is_none());
        assert!(load_local_image_bytes("data:image/png;base64,AAAA", None).is_none());
        assert!(load_local_image_bytes("Z:/definitely-missing.png", None).is_none());
    }

    #[test]
    fn local_loader_rejects_oversized_file_before_reading() {
        let root = std::env::temp_dir().join(format!("rumark-export-big-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let path = root.join("huge.png");
        let file = std::fs::File::create(&path).expect("create");
        file.set_len((super::MAX_IMAGE_BYTES + 1) as u64)
            .expect("set len");
        drop(file);
        assert!(
            load_local_image_bytes("huge.png", Some(&root)).is_none(),
            "超过上限的文件不应读入内存"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn local_loader_reads_relative_file_against_base_dir() {
        let root = std::env::temp_dir().join(format!("rumark-export-img-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("assets")).expect("temp dir");
        std::fs::write(root.join("assets/pic.png"), b"fake-png-bytes").expect("write image");
        let bytes =
            load_local_image_bytes("./assets/pic.png", Some(&root)).expect("should load image");
        assert_eq!(bytes, b"fake-png-bytes");
        let _ = std::fs::remove_dir_all(root);
    }

    /// 内嵌 SVG 图片（如 docs/image-sample.md）在 PDF / DOCX 导出中应栅格化为 PNG，
    /// 且图中的 `<text>` 必须可见，而不是只剩 alt 占位或空白图。
    #[cfg(any(feature = "export-pdf", feature = "export-docx"))]
    #[test]
    fn embedded_svg_data_uri_rasterizes_with_text() {
        use base64::Engine as _;

        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><rect width="120" height="60" fill="#5B8DEF"/><text x="60" y="36" font-size="16" fill="white" text-anchor="middle">SVG</text></svg>"##;
        let uri = format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(svg.as_bytes())
        );
        let bytes = super::load_image_bytes(&uri, None).expect("内嵌 SVG 应成功栅格化");
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "应为 PNG");
        let rgba = image::load_from_memory(&bytes)
            .expect("PNG 可解码")
            .to_rgba8();
        let blue = rgba.get_pixel(4, 4).0;
        assert!(
            rgba.pixels()
                .any(|pixel| pixel.0[0] == 255 && pixel.0[1] == 255 && pixel.0[2] == 255),
            "白色文字像素应可见（背景色：{blue:?}）"
        );
    }
}
