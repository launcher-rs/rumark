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

/// 把已写入的 SAF 临时文件复制到应用缓存，返回副本路径。
///
/// 框架在 `SavePath::commit()` 成功后会删除临时文件；副本让文档标题、
/// 工作区路径与再次「另存为」的建议文件名在导出后仍然可用。
pub(crate) fn remember_saved_copy(source: &Path) -> Option<PathBuf> {
    let file_name = source.file_name()?;
    let root = cache_root()?.join("saved");
    let dir = root.join(uuid::Uuid::new_v4().to_string());
    let target = dir.join(file_name);
    crate::atomic_file::copy_file(source, &target).ok()?;
    Some(target)
}
