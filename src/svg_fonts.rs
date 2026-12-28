//! SVG 栅格化补充字体候选：屏幕渲染与导出 PNG 共用。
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

/// 桌面 / WSL / Linux 下导出 Mermaid PNG 时补充加载的 CJK 字体候选。
///
/// `fontdb::load_system_fonts()` 在精简 Linux（尤其 WSL 默认安装）下往往只扫到
/// DejaVu 等纯拉丁字体，Mermaid 图里的中文标签会变成 □ 方块；WSL 可直接读
/// `/mnt/c/Windows/Fonts` 下的微软雅黑/黑体，原生 Linux 尝试 Noto CJK / 文泉驿。
#[cfg(not(target_os = "android"))]
pub(crate) const DESKTOP_CJK_FONT_CANDIDATES: &[&str] = &[
    // WSL：Windows 盘符默认挂载点
    "/mnt/c/Windows/Fonts/msyh.ttc",
    "/mnt/c/Windows/Fonts/msyhbd.ttc",
    "/mnt/c/Windows/Fonts/simhei.ttf",
    "/mnt/c/Windows/Fonts/Deng.ttf",
    "/mnt/c/Windows/Fonts/simsun.ttc",
    // Linux 常见 CJK 字体
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    "/usr/share/fonts/truetype/arphic/uming.ttc",
    // macOS
    "/System/Library/Fonts/PingFang.ttc",
    // Windows（load_system_fonts 通常已覆盖，显式加载兜底）
    "C:/Windows/Fonts/msyh.ttc",
    "C:/Windows/Fonts/simhei.ttf",
];
