//! Rumark：基于 rgpui 的块式 Markdown 编辑器。
//!
//! 从命令行参数读取文件路径，首文件打开一个多标签窗口、其余文件在该窗口开标签；无参数时创建单个空窗口。

// 桌面端 release 走 Windows 图形子系统（无控制台）；启用 `tui` feature 时
// 保持 console 子系统，终端才能继承标准输入输出。
#![cfg_attr(
    all(not(debug_assertions), not(feature = "tui")),
    windows_subsystem = "windows"
)]
// TUI 构建为了复用导出与编辑器代码，仍会编译偏好设置窗口、快捷键面板、
// Windows 文件关联等桌面专属模块，但这些入口在单窗口终端下不会被调用。
#![cfg_attr(feature = "tui", allow(dead_code))]

#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;
#[cfg(not(target_family = "wasm"))]
#[cfg(target_os = "macos")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(not(target_family = "wasm"))]
#[cfg(target_os = "macos")]
use futures::{StreamExt, channel::mpsc};
#[cfg(not(target_family = "wasm"))]
use rgpui::*;

/// Web 平台专属的 DOM 所见即所得编辑器；桌面端不编译这部分。
#[cfg(target_family = "wasm")]
#[path = "web/mod.rs"]
mod web_editor;

#[cfg(not(target_family = "wasm"))]
mod app_identity;
#[cfg(not(target_family = "wasm"))]
mod app_menu;
#[cfg(not(target_family = "wasm"))]
mod atomic_file;
/// 成对符号自动补全：桌面与 Web 共用配对规则。
mod auto_pair;
/// 外部自动化（控制通道 + 命令注册），仅 `automation` feature 启用时编译。
#[cfg(all(not(target_family = "wasm"), feature = "automation"))]
mod automation;
/// 书籍导出：汇总 mdbook 风格目录下的章节。
#[cfg(not(target_family = "wasm"))]
mod book;
#[cfg(not(target_family = "wasm"))]
mod components;
#[cfg(not(target_family = "wasm"))]
mod config;
/// UTC 时间换算：EPUB 时间戳与博客 Front Matter 日期共用。
mod date_time;
/// 桌面 / TUI 自定义提示弹窗：主题化、自适应宽度且详情可换行滚动。
#[cfg(not(target_family = "wasm"))]
mod desktop_prompt;
#[cfg(not(target_family = "wasm"))]
mod editor;
/// 编辑区排版偏好（内容宽度比例与行距）：桌面与 Web 共用。
mod editor_layout;
/// PDF/DOCX 全关时共享块模型暂无调用方，条件放行死代码警告。
/// Web 端也需要它的 rich_text 子模块做一键复制排版（纯 Rust，无桌面依赖），
/// wasm 下导出格式的大部分代码本就按平台裁剪，同样放行。
#[cfg_attr(
    any(
        target_family = "wasm",
        not(any(
            feature = "export-pdf",
            feature = "export-docx",
            feature = "export-epub"
        ))
    ),
    allow(dead_code)
)]
mod export;
#[cfg(not(target_family = "wasm"))]
#[cfg(any(target_os = "macos", test))]
mod file_url;
/// YAML Front Matter 识别与保留：桌面、Web 与导出路径共用。
mod front_matter;
/// 界面语言层：桌面与 Web 共用，内置词条经 include_str! 内嵌。
/// Web 端只用取词条相关 API，桌面专属的导入/切换接口在 wasm 下放行死代码警告。
#[cfg_attr(target_family = "wasm", allow(dead_code))]
mod i18n;
/// 图片上传到图床（自定义 HTTP 端点）：依赖 reqwest，仅桌面 / Android。
#[cfg(not(target_family = "wasm"))]
mod image_upload;
/// HTML 导入转 Markdown：桌面菜单、拖放与 Web 打开 / 拖入共用。
mod import;
/// 输入时的 Markdown 结构识别（有序列表前缀、管道表格行）：桌面与 Web 共用。
mod markdown_input;
#[cfg(not(target_family = "wasm"))]
mod net;
/// 手动分页标记：导出与打印共用。
mod page_break;
/// 文件/文件夹选择与另存路径提示（TUI 下为应用内路径输入浮层）。
#[cfg(not(target_family = "wasm"))]
mod path_prompt;
/// 博客 / 静态站点发布：写带 Front Matter 的 Markdown 到目标目录。
#[cfg(not(target_family = "wasm"))]
mod publish;
mod svg_fonts;
#[cfg(not(target_family = "wasm"))]
mod text_offsets;
/// 文本统计（字数/字符数/阅读时长），桌面状态栏与 Web 编辑器共用。
mod text_stats;
#[cfg(not(target_family = "wasm"))]
mod theme;
/// 正文目录标记 `[TOC]`：桌面 / Web 渲染与导出共用。
mod toc;
/// Unix / WSL 终端能力探测：用原始 tty 应答启用 SixelHybrid / KGP 高清位图。
#[cfg(all(feature = "tui", not(target_family = "wasm")))]
mod tui_probe;
#[cfg(not(target_family = "wasm"))]
mod update;
/// 双向链接 `[[页面名]]` 的共享规范化、匹配与 Web 改写（桌面与 Web 共用）。
mod wiki_link;
#[cfg(not(target_family = "wasm"))]
#[cfg(target_os = "windows")]
mod windows_integration;

#[cfg(not(target_family = "wasm"))]
use app_menu::{init as init_app_menu, open_editor_window, open_editor_window_loading};
#[cfg(not(target_family = "wasm"))]
use components::init_with_keybindings as init_editor;
#[cfg(not(target_family = "wasm"))]
#[cfg(target_os = "macos")]
use file_url::parse_file_url;

#[cfg(all(not(target_family = "wasm"), feature = "gui"))]
actions!(inspector_demo, [ToggleInspector]);

/// Web 入口：直接交给 DOM 编辑器，与桌面主循环互不编译到对方目标。
#[cfg(target_family = "wasm")]
fn main() {
    web_editor::run();
}

/// 按启动偏好打开初始窗口。
///
/// 需要打开最近文件时先出窗显示加载态，文件读取交给后台，避免大文档
/// 挡在首帧之前；读取失败由编辑器侧弹窗说明并保持空文档。
#[cfg(not(target_family = "wasm"))]
fn open_startup_window(cx: &mut App, startup_open: config::StartupOpenPreference) {
    if startup_open == config::StartupOpenPreference::LastOpenedFile
        && let Some(path) = config::first_existing_recent_markdown_file()
    {
        open_editor_window_loading(cx, path);
        return;
    }

    open_editor_window(cx, String::new(), None);
}

/// 命令行无界面导出的目标格式。
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliExportFormat {
    Pdf,
    Docx,
    Epub,
}

#[cfg(not(target_family = "wasm"))]
impl CliExportFormat {
    /// 解析格式名（大小写不敏感）。
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "pdf" => Some(Self::Pdf),
            "docx" => Some(Self::Docx),
            "epub" => Some(Self::Epub),
            _ => None,
        }
    }

    /// 默认输出扩展名。
    fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Epub => "epub",
        }
    }
}

/// 无界面导出请求：`rumark --export <format> INPUT [-o OUTPUT] [--book]`。
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, PartialEq, Eq)]
struct ExportRequest {
    format: CliExportFormat,
    input: PathBuf,
    output: Option<PathBuf>,
    /// 把输入目录当作书籍（含 book.toml）汇总导出。
    book: bool,
}

/// 命令行解析结果（仅桌面平台）。
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
enum CliInvocation {
    /// 打印该文本后直接退出（`--version` / `--help`）。
    Print(String),
    /// 未知选项：提示后以失败码退出。
    UnknownOption(String),
    /// 参数组合无效：提示后以失败码退出。
    Error(String),
    /// 正常启动：待打开的文件、是否后台运行与是否开启控制通道。
    Launch {
        paths: Vec<PathBuf>,
        detach: bool,
        control_channel: bool,
    },
    /// 无界面导出：渲染后写盘退出。
    Export(ExportRequest),
}

/// 解析命令行参数（纯函数，便于单测）。
#[cfg(not(target_family = "wasm"))]
fn parse_cli_args(args: &[String]) -> CliInvocation {
    let mut detach = false;
    let mut control_channel = false;
    let mut book = false;
    let mut input_paths = Vec::new();
    let mut export: Option<CliExportFormat> = None;
    let mut output: Option<PathBuf> = None;

    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--version" | "-v" => {
                return CliInvocation::Print(format!("rumark {}\n", env!("CARGO_PKG_VERSION")));
            }
            "--help" | "-h" => {
                return CliInvocation::Print(format!(
                    "\
rumark {version} - A block-based Markdown editor

USAGE:
    rumark [OPTIONS] [FILES...]
    rumark --export <pdf|docx|epub> INPUT [-o OUTPUT] [--book]

OPTIONS:
    -v, --version        Print version information
    -h, --help           Print this help message
    -d, --detach         Launch in background (non-blocking)
        --control-channel    Expose a local control channel (needs automation feature)
    -e, --export FORMAT  Render INPUT to FORMAT and exit (no window)
    -o, --output PATH    Output path for --export (default: INPUT with new extension)
        --book           Treat INPUT as a book directory (contains book.toml)

FILES:
    One or more markdown files to open. If no files are specified,
    opens an empty document.
",
                    version = env!("CARGO_PKG_VERSION")
                ));
            }
            "--detach" | "-d" => {
                detach = true;
            }
            "--control-channel" => {
                control_channel = true;
            }
            "--book" => {
                book = true;
            }
            "--export" | "-e" => {
                let Some(value) = iter.next() else {
                    return CliInvocation::Error("--export requires a format".to_string());
                };
                let Some(format) = CliExportFormat::parse(value) else {
                    return CliInvocation::Error(format!(
                        "unsupported export format: {value} (expected pdf, docx or epub)"
                    ));
                };
                export = Some(format);
            }
            "--output" | "-o" => {
                let Some(value) = iter.next() else {
                    return CliInvocation::Error("--output requires a path".to_string());
                };
                output =
                    Some(crate::components::markdown::image::resolve_local_image_path(value, None));
            }
            option if option.starts_with('-') => {
                return CliInvocation::UnknownOption(option.to_string());
            }
            path => {
                // WSL 下命令行可能直接传 Windows 盘符路径（`C:/...` / `F:\...`），
                // 统一映射到 `/mnt/<drive>/...`，与文档内图片路径规则一致。
                input_paths
                    .push(crate::components::markdown::image::resolve_local_image_path(path, None));
            }
        }
    }

    if let Some(format) = export {
        if input_paths.len() != 1 {
            return CliInvocation::Error(
                "--export requires exactly one input Markdown file".to_string(),
            );
        }
        return CliInvocation::Export(ExportRequest {
            format,
            input: input_paths.remove(0),
            output,
            book,
        });
    }
    if output.is_some() {
        return CliInvocation::Error("--output is only valid together with --export".to_string());
    }
    if book {
        return CliInvocation::Error("--book is only valid together with --export".to_string());
    }

    CliInvocation::Launch {
        paths: input_paths,
        detach,
        control_channel,
    }
}

/// 无界面导出：渲染 Markdown 文件并写盘，返回进程退出码。
#[cfg(not(target_family = "wasm"))]
fn run_cli_export(request: &ExportRequest) -> i32 {
    use crate::export::ExportOptions;

    // 书籍模式：输入是含 book.toml 的目录，先汇总章节再走同一导出管线。
    let (markdown, title, base_dir) = if request.book {
        let manifest = match crate::book::load_book(&request.input) {
            Ok(manifest) => manifest,
            Err(err) => {
                eprintln!("failed to load book '{}': {err:#}", request.input.display());
                return 1;
            }
        };
        let markdown = match crate::book::book_markdown(&manifest) {
            Ok(markdown) => markdown,
            Err(err) => {
                eprintln!("failed to read book chapters: {err:#}");
                return 1;
            }
        };
        (markdown, manifest.title, Some(request.input.join("src")))
    } else {
        let markdown = match crate::editor::read_markdown_file(&request.input) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("failed to read '{}': {err:#}", request.input.display());
                return 1;
            }
        };
        let title = request
            .input
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or("untitled")
            .to_string();
        let base_dir = request.input.parent().map(std::path::Path::to_path_buf);
        (markdown, title, base_dir)
    };
    let options = ExportOptions {
        title,
        include_toc: false,
        base_dir,
    };
    let format = request.format;
    let rendered: anyhow::Result<Vec<u8>> = match format {
        #[cfg(feature = "export-pdf")]
        CliExportFormat::Pdf => export::pdf::render_pdf_bytes(&markdown, &options),
        #[cfg(feature = "export-docx")]
        CliExportFormat::Docx => export::docx::render_docx_bytes(&markdown, &options),
        #[cfg(feature = "export-epub")]
        CliExportFormat::Epub => export::epub::render_epub_bytes(&markdown, &options),
        // 三种格式的 feature 全开时上面的分支已覆盖全部取值，此臂只服务于裁剪构建。
        #[cfg(not(all(
            feature = "export-pdf",
            feature = "export-docx",
            feature = "export-epub"
        )))]
        _ => {
            // 裁剪构建里没有可用渲染器：显式消费参数避免未使用告警。
            let _ = (&markdown, &options);
            Err(anyhow::anyhow!(
                "this build does not support {} export",
                format.extension()
            ))
        }
    };
    let bytes = match rendered {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("failed to export {}: {err:#}", format.extension());
            return 1;
        }
    };
    let output = request
        .output
        .clone()
        .unwrap_or_else(|| request.input.with_extension(format.extension()));
    match crate::atomic_file::write_bytes(&output, &bytes) {
        Ok(()) => {
            println!("{}", output.display());
            0
        }
        Err(err) => {
            eprintln!("failed to write '{}': {err:#}", output.display());
            1
        }
    }
}

/// 选择应用后端：编译期由 `tui` feature 决定，启用时整份二进制是终端版，
/// 否则是桌面 GUI 版。两种后端都没选时只编译校验用入口，不构建平台。
/// Android 实际入口在 `lib.rs::android_main`，那里单独注入系统字体资产源。
#[cfg(all(not(target_family = "wasm"), any(feature = "gui", feature = "tui")))]
fn app_backend() -> Application {
    #[cfg(feature = "tui")]
    {
        // WSL/Linux 下先于框架探测终端真实能力：crossterm 的 poll 会吞掉
        // DA1 / CSI 16 t 应答，导致框架误判为 Text 半块字符模式。
        #[cfg(not(target_os = "windows"))]
        tui_probe::configure_unix_tui_render_mode();
        rgpui_platform::tui_application()
    }
    #[cfg(not(feature = "tui"))]
    {
        rgpui_platform::application()
    }
}

/// 未选后端（`--no-default-features`）时的入口：仅用于最小编译校验，
/// 真正运行需启用默认 `gui` feature 或 `--features tui`。
#[cfg(all(
    not(target_family = "wasm"),
    not(any(feature = "gui", feature = "tui"))
))]
fn main() {
    eprintln!("rumark 需要构建后端：请使用默认 `gui` feature 或 `--features tui`。");
}

/// 解析命令行参数并启动桌面应用主循环。
#[cfg(all(not(target_family = "wasm"), any(feature = "gui", feature = "tui")))]
fn main() {
    // 框架及其平台后端的诊断日志：不调用则 `log` 输出全部静默丢弃。
    // 默认只留 error，`RUST_LOG=debug` 等可提高；release 下 Windows 无
    // 控制台，需重定向 stderr 或从终端启动才看得到。
    #[cfg(feature = "tui")]
    if std::env::var_os("RUST_LOG").is_none() {
        // TUI 直接输出在用户终端：图片测试文档故意包含缺失文件与 404 链接，
        // `rgpui::asset_cache` 的 error（还会附上完整 HTML 响应体）会刷满终端
        // 滚动区；默认静默，显式设置 RUST_LOG 时仍可按需打开。
        unsafe { std::env::set_var("RUST_LOG", "error,rgpui::asset_cache=off") };
    }
    #[cfg(not(target_family = "wasm"))]
    init_logging();

    let args: Vec<String> = std::env::args().collect();
    let (input_paths, detach, control_channel) = {
        match parse_cli_args(&args) {
            CliInvocation::Print(text) => {
                print!("{text}");
                return;
            }
            CliInvocation::UnknownOption(option) => {
                eprintln!("Unknown option: {option}");
                std::process::exit(1);
            }
            CliInvocation::Error(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
            CliInvocation::Export(request) => {
                std::process::exit(run_cli_export(&request));
            }
            CliInvocation::Launch {
                paths,
                detach,
                control_channel,
            } => (paths, detach, control_channel),
        }
    };

    #[cfg(not(target_os = "macos"))]
    let _ = detach;
    #[cfg(not(feature = "automation"))]
    let _ = control_channel;

    // macOS 下按需脱离终端后台运行
    // 待办：其他平台可能也需要适配
    #[cfg(target_os = "macos")]
    if detach {
        use std::process::Command;

        // 以去掉 --detach 参数的方式在后台重新启动应用
        let exe_path = std::env::current_exe().expect("Failed to get executable path");
        let non_detach_args: Vec<String> = args
            .iter()
            .filter(|arg| *arg != "--detach" && *arg != "-d")
            .cloned()
            .collect();

        Command::new(exe_path)
            .args(&non_detach_args[1..])
            .spawn()
            .expect("Failed to detach process");

        return;
    }

    // 单实例模式（Typora 式）：已有实例在运行时，把本次要打开的文档路径写入激活请求，
    // 唤醒首个实例后直接退出；避免第二个进程覆盖会话标记并把仍在编辑的草稿误判为异常退出。
    #[cfg(all(
        feature = "gui",
        not(target_os = "android"),
        not(target_family = "wasm")
    ))]
    let single_instance = std::rc::Rc::new(
        match SingleInstance::acquire(crate::app_identity::RUMARK_APP_ID) {
            Ok(lock) => lock,
            Err(_) => {
                let cwd = std::env::current_dir().unwrap_or_default();
                let paths: Vec<String> = input_paths
                    .iter()
                    .map(|path| {
                        let absolute = if path.is_absolute() {
                            path.clone()
                        } else {
                            cwd.join(path)
                        };
                        absolute.to_string_lossy().into_owned()
                    })
                    .collect();
                let request_written = config::RumarkConfigDirs::from_system()
                    .ok()
                    .map(|dirs| {
                        let request_path = dirs.activate_request_file(std::process::id());
                        let payload = serde_json::to_string(&paths).unwrap_or_default();
                        crate::atomic_file::write_text(&request_path, &payload)
                            .map(|_| request_path)
                    })
                    .transpose();
                match request_written {
                    Ok(Some(request_path)) => {
                        // 慢磁盘上「唤醒事件」可能早于首实例看到请求文件；
                        // 请求文件由首实例读取后删除，因此循环重发唤醒直到确认被消费，
                        // 否则进程直接退出会让双击「转圈半天却没打开文档」。
                        for _ in 0..8 {
                            let _ = send_activate_to_existing(crate::app_identity::RUMARK_APP_ID);
                            let mut handled = false;
                            for _ in 0..6 {
                                std::thread::sleep(std::time::Duration::from_millis(50));
                                if !request_path.exists() {
                                    handled = true;
                                    break;
                                }
                            }
                            if handled {
                                break;
                            }
                        }
                    }
                    _ => {
                        let _ = send_activate_to_existing(crate::app_identity::RUMARK_APP_ID);
                    }
                }
                return;
            }
        },
    );
    // app.run 要求 'static 闭包：传入 Arc 克隆，锁本体留到 main 返回才释放，
    // 事件循环期间始终持有单实例锁。
    #[cfg(all(
        feature = "gui",
        not(target_os = "android"),
        not(target_family = "wasm")
    ))]
    let single_instance_for_app = std::rc::Rc::clone(&single_instance);

    #[cfg(target_os = "macos")]
    let (open_file_tx, mut open_file_rx) = mpsc::unbounded::<PathBuf>();
    #[cfg(target_os = "macos")]
    let open_file_requested = Arc::new(AtomicBool::new(false));

    let app = app_backend();

    #[cfg(target_os = "macos")]
    {
        let open_file_requested_for_callback = open_file_requested.clone();
        app.on_open_urls(move |urls| {
            for url in urls {
                let Some(path) = parse_file_url(&url) else {
                    continue;
                };
                open_file_requested_for_callback.store(true, Ordering::SeqCst);
                let _ = open_file_tx.unbounded_send(path);
            }
        });
    }

    app.run(move |cx: &mut App| {
        let (preferences, recovery) =
            config::load_or_create_app_preferences().unwrap_or_else(|_| (Default::default(), None));
        // 配置损坏时已备份原文件并重建默认配置：登记提示，由首个窗口弹窗告知用户。
        if let Some(recovery) = recovery {
            config::PendingConfigRecovery::set(cx, recovery);
        }
        crate::i18n::init_with_language_id(cx, &preferences.default_language_id);
        crate::theme::init(cx, &preferences.default_theme_id);
        desktop_prompt::install(cx);
        config::EditorSettings::init(cx, preferences.table_headers_visible);
        net::install_http_client(cx);
        cx.set_global(wiki_link::WikiLinkCache::default());
        // 注册 rgpui 输入控件的 Enter、Backspace、Delete 等按键动作。
        rgpui::input_ui::init(cx);
        init_editor(cx, &preferences.keybindings);
        // 工作区文件树的键盘导航（上/下/左/右）绑定。
        rgpui::tree::init(cx);
        init_app_menu(cx);
        // 外部自动化：仅显式 `--control-channel` 且编译了 automation feature 时监听。
        #[cfg(feature = "automation")]
        if control_channel {
            automation::start_control_channel(cx);
        }
        // 注册单实例激活回调：再次启动 rumark 时在当前实例中聚焦/打开文档。
        #[cfg(all(
            feature = "gui",
            not(target_os = "android"),
            not(target_family = "wasm")
        ))]
        single_instance_for_app.on_activate(cx, app_menu::handle_activate_request);

        // 启动会话标记：仅标记对应 PID 已退出时才判定异常退出并提示草稿恢复。
        #[cfg(feature = "gui")]
        let mut session_start = crate::editor::SessionStart::Clean;
        #[cfg(feature = "gui")]
        if let Ok(dirs) = config::RumarkConfigDirs::from_system() {
            match crate::editor::begin_session(&dirs) {
                Ok(start) => session_start = start,
                Err(err) => eprintln!("failed to start autosave session: {err:#}"),
            }
        }
        // Windows 下关闭最后一个窗口时 app.run() 之后的代码未必执行，
        // 因此退出回调与最后一个窗口关闭时都要同步清理会话标记与草稿。
        #[cfg(feature = "gui")]
        {
            cx.on_app_quit(|_cx| async {
                if let Ok(dirs) = config::RumarkConfigDirs::from_system() {
                    crate::editor::end_session(&dirs);
                }
            })
            .detach();
            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty()
                    && let Ok(dirs) = config::RumarkConfigDirs::from_system()
                {
                    crate::editor::end_session(&dirs);
                }
            })
            .detach();
        }

        // 检查器（F12 调试面板）仅 GUI 构建启用；纯 TUI 不需要，连 action 一起裁掉。
        // F12 用全局动作 helper（全局绑定 + 打活动窗口 + spawn 延后更新），
        // 不依赖视图焦点链。
        #[cfg(feature = "gui")]
        {
            cx.enable_default_inspector();

            cx.on_global_action(ToggleInspector, Some("f12"), |window, cx| {
                window.toggle_inspector(cx);
            });
        }

        #[cfg(target_os = "macos")]
        cx.spawn(async move |cx| {
            while let Some(path) = open_file_rx.next().await {
                let _ = cx.update(move |cx| {
                    // macOS Finder 打开文件：优先在当前多标签窗口按标签打开（去重/复用空白标签）。
                    app_menu::open_file_preferring_blank_window(cx, path, cx.active_window());
                });
            }
        })
        .detach();

        if input_paths.is_empty() {
            #[cfg(target_os = "macos")]
            {
                let startup_open = preferences.startup_open;
                let open_file_requested = open_file_requested.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(150))
                        .await;
                    if !open_file_requested.load(Ordering::SeqCst) {
                        let _ = cx.update(move |cx| {
                            open_startup_window(cx, startup_open);
                            #[cfg(feature = "gui")]
                            app_menu::offer_draft_recovery(cx, session_start);
                        });
                    }
                })
                .detach();
            }

            #[cfg(not(target_os = "macos"))]
            {
                open_startup_window(cx, preferences.startup_open);
                #[cfg(feature = "gui")]
                app_menu::offer_draft_recovery(cx, session_start);
            }

            return;
        }

        for (index, path) in input_paths.iter().enumerate() {
            let absolute_path = if path.is_absolute() {
                path.clone()
            } else {
                match std::env::current_dir() {
                    Ok(cwd) => cwd.join(path),
                    Err(_) => path.clone(),
                }
            };
            if index == 0 || cfg!(target_os = "android") {
                // 首个文件先出窗（异步后台读取），其余文件作为标签页加入当前窗口。
                open_editor_window_loading(cx, absolute_path);
            } else {
                let error_window = cx.active_window();
                app_menu::open_file_preferring_blank_window(cx, absolute_path, error_window);
            }
        }
        app_menu::install_menus(cx);
        cx.refresh_windows();
        #[cfg(feature = "gui")]
        app_menu::offer_draft_recovery(cx, session_start);
    });

    // 正常退出：清除会话标记与草稿，避免下次启动误提示恢复。
    #[cfg(feature = "gui")]
    if let Ok(dirs) = config::RumarkConfigDirs::from_system() {
        crate::editor::end_session(&dirs);
    }
    // 最近文件写入按防抖合并到后台：退出前把仍在防抖窗口内的记录落盘。
    config::flush_recent_files();
}

#[cfg(not(target_family = "wasm"))]
#[cfg(test)]
mod tests {
    use super::{CliExportFormat, CliInvocation, parse_cli_args};
    #[cfg(feature = "export-epub")]
    use super::{ExportRequest, run_cli_export};
    use std::path::PathBuf;

    /// 按命令行字面量构造参数（测试辅助）。
    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    /// 取启动分支的文件与后台标记（测试辅助）。
    fn launch(items: &[&str]) -> (Vec<PathBuf>, bool) {
        match parse_cli_args(&args(items)) {
            CliInvocation::Launch { paths, detach, .. } => (paths, detach),
            other => panic!("expected a launch invocation, got {other:?}"),
        }
    }

    #[test]
    fn bare_invocation_launches_an_empty_document() {
        let (paths, detach) = launch(&["rumark"]);

        assert!(paths.is_empty());
        assert!(!detach);
    }

    #[test]
    fn file_arguments_keep_their_order() {
        let (paths, _detach) = launch(&["rumark", "a.md", "docs/b.markdown", "/tmp/c.md"]);

        assert_eq!(
            paths,
            vec![
                PathBuf::from("a.md"),
                PathBuf::from("docs/b.markdown"),
                PathBuf::from("/tmp/c.md"),
            ]
        );
    }

    #[test]
    fn export_flags_parse_into_export_invocation() {
        match parse_cli_args(&args(&["rumark", "--export", "epub", "note.md"])) {
            CliInvocation::Export(request) => {
                assert_eq!(request.format, CliExportFormat::Epub);
                assert_eq!(request.input, PathBuf::from("note.md"));
                assert_eq!(request.output, None);
            }
            other => panic!("expected an export invocation, got {other:?}"),
        }
        match parse_cli_args(&args(&["rumark", "-e", "PDF", "a.md", "-o", "out.pdf"])) {
            CliInvocation::Export(request) => {
                assert_eq!(request.format, CliExportFormat::Pdf);
                assert_eq!(request.output, Some(PathBuf::from("out.pdf")));
            }
            other => panic!("expected an export invocation, got {other:?}"),
        }
    }

    #[test]
    fn book_flag_parses_with_export() {
        match parse_cli_args(&args(&["rumark", "--export", "epub", "book-dir", "--book"])) {
            CliInvocation::Export(request) => {
                assert!(request.book);
                assert_eq!(request.input, PathBuf::from("book-dir"));
            }
            other => panic!("expected an export invocation, got {other:?}"),
        }
        // --book 必须与 --export 一起用。
        assert!(matches!(
            parse_cli_args(&args(&["rumark", "--book", "a.md"])),
            CliInvocation::Error(_)
        ));
    }

    #[cfg(feature = "export-epub")]
    #[test]
    fn export_cli_renders_book_directory() {
        let root = std::env::temp_dir().join(format!(
            "rumark-cli-book-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("src")).expect("temp dir");
        std::fs::write(root.join("book.toml"), "[book]\ntitle = \"测试书\"\n")
            .expect("write config");
        std::fs::write(
            root.join("src/SUMMARY.md"),
            "- [一](one.md)\n- [二](two.md)\n",
        )
        .expect("write summary");
        std::fs::write(root.join("src/one.md"), "# 第一章\n\n内容一\n").expect("write one");
        std::fs::write(root.join("src/two.md"), "# 第二章\n\n内容二\n").expect("write two");
        let output = root.join("book.epub");
        let code = run_cli_export(&ExportRequest {
            format: CliExportFormat::Epub,
            input: root.clone(),
            output: Some(output.clone()),
            book: true,
        });
        assert_eq!(code, 0);
        let bytes = std::fs::read(&output).expect("read output");
        assert!(bytes.starts_with(b"PK"), "EPUB 应为 ZIP 容器");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn export_argument_errors_are_reported() {
        for items in [
            vec!["rumark", "--export"],
            vec!["rumark", "--export", "txt", "a.md"],
            vec!["rumark", "--export", "pdf", "a.md", "b.md"],
            vec!["rumark", "--export", "pdf"],
            vec!["rumark", "-o", "x.pdf", "a.md"],
        ] {
            assert!(
                matches!(parse_cli_args(&args(&items)), CliInvocation::Error(_)),
                "expected an error for {items:?}"
            );
        }
    }

    #[cfg(feature = "export-epub")]
    #[test]
    fn export_cli_writes_epub_file() {
        let root = std::env::temp_dir().join(format!(
            "rumark-cli-export-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("temp dir");
        let input = root.join("note.md");
        std::fs::write(&input, "# 标题\n\n正文\n").expect("write input");
        let output = root.join("out.epub");
        let code = run_cli_export(&ExportRequest {
            format: CliExportFormat::Epub,
            input,
            output: Some(output.clone()),
            book: false,
        });
        assert_eq!(code, 0);
        let bytes = std::fs::read(&output).expect("read output");
        assert!(bytes.starts_with(b"PK"), "EPUB 应为 ZIP 容器");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn detach_flags_are_recognized_in_long_and_short_form() {
        assert!(launch(&["rumark", "--detach", "a.md"]).1);
        assert!(launch(&["rumark", "-d", "a.md"]).1);
        // 后置同样生效，且不吞掉文件参数。
        let (paths, detach) = launch(&["rumark", "a.md", "-d", "b.md"]);
        assert!(detach);
        assert_eq!(paths, vec![PathBuf::from("a.md"), PathBuf::from("b.md")]);
    }

    #[test]
    fn version_and_help_short_circuit_with_text() {
        for flag in ["--version", "-v"] {
            match parse_cli_args(&args(&["rumark", flag])) {
                CliInvocation::Print(text) => {
                    assert!(text.contains("rumark "), "text: {text:?}");
                    assert!(!text.contains("USAGE"), "text: {text:?}");
                }
                other => panic!("{flag} should print, got {other:?}"),
            }
        }

        for flag in ["--help", "-h"] {
            match parse_cli_args(&args(&["rumark", flag])) {
                CliInvocation::Print(text) => {
                    assert!(text.contains("USAGE:"), "text: {text:?}");
                    assert!(text.contains("-d, --detach"), "text: {text:?}");
                }
                other => panic!("{flag} should print, got {other:?}"),
            }
        }
    }

    #[test]
    fn printing_flags_win_over_later_file_arguments() {
        // 版本/帮助在扫描到即返回，后续文件参数不再解析。
        assert!(matches!(
            parse_cli_args(&args(&["rumark", "a.md", "--version"])),
            CliInvocation::Print(_)
        ));
    }

    #[test]
    fn unknown_options_are_reported_without_launching() {
        for flag in ["--wat", "-x"] {
            match parse_cli_args(&args(&["rumark", flag])) {
                CliInvocation::UnknownOption(option) => assert_eq!(option, flag),
                other => panic!("{flag} should be unknown, got {other:?}"),
            }
        }
    }
}
