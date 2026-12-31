//! Rumark 的 Android 库入口。
//!
//! 桌面入口在 `main.rs`（bin），Android NativeActivity 需要 `cdylib` 导出 `android_main`。
//! 本文件只在 Android 目标编译：复用与桌面相同的模块集合和初始化顺序，
//! 只是把「从命令行参数选文件」换成「恢复上次最近文档（没有则打开空文档）」。
//!
//! 生成方式：`rgpui android init --fix-cargo` 已为 Cargo.toml 补好 `[lib] cdylib`
//! 与 Android 目标依赖；本文件是 docs/mobile/android-guide.md「已有项目接入」的落地示例。

#![cfg(target_os = "android")]

use rgpui::*;

mod android_paths;
mod app_identity;
mod app_menu;
mod atomic_file;
mod auto_pair;
mod book;
mod components;
mod config;
mod date_time;
mod editor;
mod editor_layout;
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
mod export;
mod front_matter;
mod i18n;
mod image_upload;
mod import;
mod markdown_input;
mod mobile_prompt;
mod net;
mod page_break;
mod path_prompt;
mod publish;
mod svg_fonts;
mod text_offsets;
mod text_stats;
mod theme;
mod toc;
mod update;
mod wiki_link;

use app_menu::{init as init_app_menu, open_editor_window, open_editor_window_loading};
use components::init_with_keybindings as init_editor;

/// Android 上 `fontdb::load_system_fonts()` 不扫描 `/system/fonts`，且 rgpui 1.9.2
/// 未随包提供字体文件，导致 SVG 光栅化时字体库为空 —— Mermaid / 公式只剩图形、
/// 所有文字都不可见。通过 `AssetSource` 把 Android 系统自带的 CJK + Latin 字体
/// 提供给 SVG 渲染器，不修改框架代码。
#[cfg(target_os = "android")]
struct AndroidSvgFontAssetSource;

#[cfg(target_os = "android")]
impl rgpui::AssetSource for AndroidSvgFontAssetSource {
    fn load(&self, path: &str) -> rgpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        static FONT_BYTES: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
        // rgpui 的 load_bundled_fonts 只会请求这两个路径；只喂第一个，避免重复加载大字体。
        if path != "fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf" {
            return Ok(None);
        }
        let bytes = FONT_BYTES.get_or_init(|| {
            for candidate in crate::svg_fonts::ANDROID_SVG_FONT_CANDIDATES {
                if let Ok(data) = std::fs::read(candidate)
                    && !data.is_empty()
                {
                    return Some(data);
                }
            }
            None
        });
        Ok(bytes
            .as_ref()
            .map(|data| std::borrow::Cow::Owned(data.clone())))
    }

    fn list(&self, _path: &str) -> rgpui::Result<Vec<rgpui::SharedString>> {
        Ok(Vec::new())
    }
}

/// Java `RumarkSplash.show()` 调：启动页开始显示，重置框架的首帧标记。
#[unsafe(no_mangle)]
pub extern "system" fn Java_launcher_rgpui_RumarkSplash_nativeSplashShown(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jobject,
) {
    rgpui_android::bridge::FIRST_FRAME_PRESENTED.store(false, std::sync::atomic::Ordering::Release);
}

/// Java `RumarkSplash` 轮询：首帧是否已真正 present（与 `RgpuiSplash` 复用同一标志）。
#[unsafe(no_mangle)]
pub extern "system" fn Java_launcher_rgpui_RumarkSplash_nativeFirstFramePresented(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jobject,
) -> jni::sys::jboolean {
    rgpui_android::bridge::FIRST_FRAME_PRESENTED.load(std::sync::atomic::Ordering::Acquire)
        as jni::sys::jboolean
}

/// Android NativeActivity 入口：初始化平台后复用桌面的全局注册与首窗口。
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    use rgpui::Application;
    use rgpui_android::bridge::{init_platform, install_panic_hook, shared_platform};

    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("rumark"),
    );
    install_panic_hook();
    // 先登记应用私有目录：随后的配置读取与缓存落盘都依赖它。
    android_paths::init(&app);

    let _platform = init_platform(&app);
    let Some(shared) = shared_platform() else {
        log::error!("rumark: 全局平台未注册");
        return;
    };

    Application::with_platform(shared.into_rc())
        .with_assets(AndroidSvgFontAssetSource)
        .run(|cx: &mut App| {
            let (preferences, recovery) = config::load_or_create_app_preferences()
                .unwrap_or_else(|_| (Default::default(), None));
            if let Some(recovery) = recovery {
                config::PendingConfigRecovery::set(cx, recovery);
            }
            i18n::init_with_language_id(cx, &preferences.default_language_id);
            theme::init(cx, &preferences.default_theme_id);
            mobile_prompt::install(cx);
            config::EditorSettings::init(cx, preferences.table_headers_visible);
            net::install_http_client(cx);
            cx.set_global(wiki_link::WikiLinkCache::default());
            rgpui::input_ui::init(cx);
            init_editor(cx, &preferences.keybindings);
            rgpui::tree::init(cx);
            init_app_menu(cx);

            // Android 没有命令行参数：优先恢复上次编辑/保存的最近文档；
            // 首次启动或上次文件已不存在时打开空文档。
            if let Some(path) = config::first_existing_recent_markdown_file() {
                open_editor_window_loading(cx, path);
            } else {
                open_editor_window(cx, String::new(), None);
            }
        });

    // 最近文件写入按防抖合并到后台：进程退出前把仍在防抖窗口内的记录落盘。
    config::flush_recent_files();
}
