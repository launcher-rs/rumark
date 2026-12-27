//! Android 系统字体候选：屏幕 SVG 渲染与导出 PNG 栅格化共用。
//!
//! `fontdb::load_system_fonts()` 在 Android 上不扫描 `/system/fonts`，
//! 而 rgpui 1.9.2 也没有内嵌字体。这里集中列出 AOSP / 常见厂商 ROM 的
//! 字体路径，保证 Mermaid / 公式在屏幕和 PDF / DOCX 导出中都能显示中文。
//!
//! 优先 CJK 字体（TTC 集合内含 Latin 字形，覆盖中英文），再补纯 Latin 字体。

#[cfg(target_os = "android")]
pub(crate) const ANDROID_SVG_FONT_CANDIDATES: &[&str] = &[
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/NotoSansSC-Regular.otf",
    "/system/fonts/NotoSansSC-Regular.ttf",
    "/system/fonts/NotoSansCJKsc-Regular.otf",
    "/system/fonts/DroidSansFallbackFull.ttf",
    "/system/fonts/DroidSansFallback.ttf",
    "/system/fonts/NotoSans-Regular.ttf",
    "/system/fonts/Roboto-Regular.ttf",
    "/product/fonts/NotoSansCJK-Regular.ttc",
];
