//! Android 应用私有目录与 SAF 保存副本。
//!
//! Android 上 `directories::ProjectDirs` 返回 `None`（dirs-sys 不为移动端提供路径），
//! 所以入口拿到 `AndroidApp` 后把应用私有 `files` / `cache` 目录登记进来；
//! 配置与缓存模块按平台取用。未登记时退回 `HOME`（应用沙箱即 HOME）下的标准子目录。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 应用私有 files 目录（`AndroidApp::internal_data_path`）。
static FILES_DIR: OnceLock<PathBuf> = OnceLock::new();
/// 应用私有 cache 目录（与 files 同级的 `cache`）。
static CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 登记 `android_main` 提供的应用私有目录（只首次生效）。
pub(crate) fn init(app: &android_activity::AndroidApp) {
    let Some(files) = app.internal_data_path() else {
        return;
    };
    let cache = files
        .parent()
        .map(|data| data.join("cache"))
        .unwrap_or_else(|| files.join("cache"));
    let _ = FILES_DIR.set(files);
    let _ = CACHE_DIR.set(cache);
}

/// 应用私有配置根目录（配置文件、语言包、主题包、最近文件历史）。
pub(crate) fn config_root() -> Option<PathBuf> {
    FILES_DIR
        .get()
        .cloned()
        .or_else(|| home_fallback().map(|home| home.join("files")))
}

/// 应用私有缓存根目录（SVG 缓存、SAF 保存副本）。
pub(crate) fn cache_root() -> Option<PathBuf> {
    CACHE_DIR
        .get()
        .cloned()
        .or_else(|| home_fallback().map(|home| home.join("cache")))
}

/// 记录应用当前主题的背景色到 `files/launch-theme`。
///
/// Android 原生 `RumarkApp` 在 Rust 首帧绘制前读取该颜色，立即把窗口背景与
/// 系统栏设成同色，并按明暗同步 `UiModeManager.setApplicationNightMode`，
/// 使系统启动画面/窗口底与 Rumark 主题一致，消除冷启动与切后台返回时的白闪。
pub(crate) fn record_launch_theme(background: rgpui::Hsla) {
    let Some(root) = config_root() else {
        return;
    };
    let rgb = background.to_rgb();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    let hex = format!(
        "#{:02x}{:02x}{:02x}\n",
        channel(rgb.r),
        channel(rgb.g),
        channel(rgb.b)
    );
    if let Err(err) = crate::atomic_file::write_text(&root.join("launch-theme"), &hex) {
        log::warn!("rumark: 写入启动主题颜色失败: {err:#}");
    }
}

/// 未登记时用应用沙箱的 `HOME` 推导私有目录。
fn home_fallback() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// 路径是否位于应用私有目录（SAF 导入缓存 / 保存副本）。
///
/// 这类路径只是应用内部的临时副本，不能当作真实文档原地写回：
/// 保存时要重新走系统「另存为」导出到用户选择的位置。
pub(crate) fn is_private_path(path: &Path) -> bool {
    [config_root(), cache_root()]
        .into_iter()
        .flatten()
        .any(|root| path.starts_with(root))
}

/// 保存副本根目录：放在应用私有 `files` 目录下，避免系统清理缓存时把
/// 用户刚保存的文档副本（重启恢复与最近文件列表的落点）一并删掉。
fn saved_root() -> Option<PathBuf> {
    Some(config_root()?.join("saved"))
}

/// 把已写入的 SAF 临时文件复制到应用私有目录，返回副本路径。
///
/// 框架在 `SavePath::commit()` 成功后会删除临时文件；副本让文档标题、
/// 工作区路径与再次「另存为」的建议文件名在导出后仍然可用，同时作为
/// 重启恢复的本地内容。若目标来自 SAF（`uri` 为 `Some`），在同级写一份
/// `<uuid>.uri` 侧车文件记录目标 URI，恢复后再次保存可直接写回原位置。
pub(crate) fn remember_saved_copy(
    source: &Path,
    uri: Option<&str>,
    display_name: Option<&str>,
) -> Option<PathBuf> {
    // 用户在系统另存框里改过的名字才是文档真实文件名；仅取末段，防路径穿越。
    let file_name = display_name
        .and_then(|name| Path::new(name).file_name())
        .map(|name| name.to_os_string())
        .filter(|name| !name.is_empty())
        .or_else(|| source.file_name().map(|name| name.to_os_string()))?;
    let id = uuid::Uuid::new_v4().to_string();
    let root = saved_root()?;
    let dir = root.join(&id);
    let target = dir.join(&file_name);
    crate::atomic_file::copy_file(source, &target).ok()?;
    if let Some(uri) = uri.filter(|uri| !uri.trim().is_empty()) {
        let sidecar = root.join(format!("{id}.uri"));
        let _ = crate::atomic_file::write_text(&sidecar, uri.trim());
    }
    Some(target)
}

/// 读取导入副本记录的源 SAF URI 侧车文件名（与 Java `RgpuiPathPicker` 一致）。
const SOURCE_URI_SIDECAR: &str = ".rgpui-source-uri";
/// 文件选择器导入副本的目录名前缀（位于应用私有 files 目录下）。
const IMPORT_DIR_PREFIX: &str = "rgpui-import-";

/// 读取保存副本记录的 SAF 目标 URI（无侧车或内容为空时返回 `None`）。
pub(crate) fn saved_uri_for_path(path: &Path) -> Option<String> {
    let dir = path.parent()?;
    let id = dir.file_name()?.to_string_lossy();
    let sidecar = saved_root()?.join(format!("{id}.uri"));
    let text = std::fs::read_to_string(sidecar).ok()?;
    let uri = text.trim();
    (!uri.is_empty()).then(|| uri.to_string())
}

/// 解析当前本地路径对应的原 SAF 文档 URI。
///
/// 两类私有副本需要识别：另存成功后保留的 `saved/<uuid>/<name>` 副本
/// 记录在 `<saved>/<uuid>.uri`；系统文件选择器打开的已有文档副本放在
/// `files/rgpui-import-<uuid>/`，其源 URI 写在同一目录的隐藏侧车里。
/// 拿到 URI 后保存可直接写回原位置，而不再弹出系统另存对话框。
pub(crate) fn document_uri_for_path(path: &Path) -> Option<String> {
    saved_uri_for_path(path).or_else(|| import_source_uri(path))
}

/// 读取文件选择器导入目录中的源 SAF URI 侧车。
fn import_source_uri(path: &Path) -> Option<String> {
    if !is_private_path(path) {
        return None;
    }
    let parent = path.parent()?;
    let dir_name = parent.file_name()?.to_str()?;
    if !dir_name.starts_with(IMPORT_DIR_PREFIX) {
        return None;
    }
    let text = std::fs::read_to_string(parent.join(SOURCE_URI_SIDECAR)).ok()?;
    let uri = text.trim();
    // 只接受 SAF 文档 URI，避免异常侧车内容把普通路径当 URI 写入。
    uri.starts_with("content://")
        .then(|| uri.to_string())
        .filter(|uri| uri.len() > "content://".len())
}
