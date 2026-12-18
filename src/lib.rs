//! 拾墨 Rumark 的 Android 库入口。
//!
//! 桌面入口在 `main.rs`（bin），Android NativeActivity 需要 `cdylib` 导出 `android_main`。
//! 本文件只在 Android 目标编译：复用与桌面相同的模块集合和初始化顺序，
//! 只是把「从命令行参数选文件」换成「打开一个空文档窗口」。
//!
//! 生成方式：`rgpui android init --fix-cargo` 已为 Cargo.toml 补好 `[lib] cdylib`
//! 与 Android 目标依赖；本文件是 docs/mobile/android-guide.md「已有项目接入」的落地示例。

#![cfg(target_os = "android")]

use rgpui::*;

mod android_paths;
mod app_identity;
mod app_menu;
mod atomic_file;
mod components;
mod config;
mod editor;
#[cfg(any(feature = "export-pdf", feature = "export-docx"))]
mod export;
mod i18n;
mod net;
mod text_offsets;
mod theme;
mod update;

use app_menu::{init as init_app_menu, open_editor_window};
use components::init_with_keybindings as init_editor;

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

    Application::with_platform(shared.into_rc()).run(|cx: &mut App| {
        let (preferences, recovery) =
            config::load_or_create_app_preferences().unwrap_or_else(|_| (Default::default(), None));
        if let Some(recovery) = recovery {
            config::PendingConfigRecovery::set(cx, recovery);
        }
        i18n::init_with_language_id(cx, &preferences.default_language_id);
        theme::init(cx, &preferences.default_theme_id);
        config::EditorSettings::init(cx, preferences.table_headers_visible);
        net::install_http_client(cx);
        rgpui::input_ui::init(cx);
        init_editor(cx, &preferences.keybindings);
        rgpui::tree::init(cx);
        init_app_menu(cx);

        // Android 没有命令行参数：直接打开空文档（后续可接 SAF 打开 .md）。
        open_editor_window(cx, String::new(), None);
    });
}
