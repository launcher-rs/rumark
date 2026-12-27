//! 应用偏好与导入配置包共用的用户配置工具。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
#[cfg(not(target_os = "android"))]
use directories::ProjectDirs;
use serde_json::Value;

pub(crate) mod preferences;

#[cfg(not(feature = "tui"))]
pub(crate) use preferences::open_preferences_window;
pub(crate) use preferences::{
    ConfigRecoveryReason, EditorSettings, ExportThemeMode, ImagePasteBehavior,
    PendingConfigRecovery, apply_configured_language, apply_configured_theme,
    import_language_config_and_select, import_theme_config_and_select,
    load_or_create_app_preferences, read_app_preferences, set_publish_dir,
};
#[cfg(feature = "export-pdf")]
pub(crate) use preferences::{
    PDF_FONT_SIZE_DEFAULT, PDF_FONT_SIZE_MAX, PDF_FONT_SIZE_MIN, PDF_MARGIN_DEFAULT,
    PDF_MARGIN_MAX, PDF_MARGIN_MIN,
};
// 最近文件恢复在桌面与 Android 启动流程都用：桌面按启动偏好决定，
// Android 始终优先恢复上次文档。
#[cfg(not(target_os = "android"))]
pub(crate) use preferences::StartupOpenPreference;
pub(crate) use preferences::first_existing_recent_markdown_file;

/// 最近文件历史保留上限：菜单逐条列出，数量过多既占空间又难查找。
pub(crate) const RECENT_LIMIT: usize = 10;

// 测试用：按线程统计 `recent_path_key` 调用次数，防止去重退回 O(N²) 的 canonicalize。
#[cfg(test)]
thread_local! {
    static RECENT_PATH_KEY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn take_recent_path_key_calls() -> usize {
    RECENT_PATH_KEY_CALLS.with(|count| count.replace(0))
}

/// Rumark 拥有的跨平台配置目录。
#[derive(Debug, Clone)]
pub(crate) struct RumarkConfigDirs {
    root: PathBuf,
}

impl RumarkConfigDirs {
    /// 解析平台相关的应用配置目录。
    ///
    /// rgpui 目前不提供应用配置路径，因此用户导入的语言包与主题包
    /// 存放在 `directories::ProjectDirs` 返回的系统位置下；
    /// Android 上 `ProjectDirs` 不可用，改取入口登记的应用私有 files 目录。
    pub(crate) fn from_system() -> anyhow::Result<Self> {
        #[cfg(target_os = "android")]
        let root = crate::android_paths::config_root()
            .context("failed to resolve the Rumark config directory")?;
        #[cfg(not(target_os = "android"))]
        let root = {
            let dirs = ProjectDirs::from("rs", "launcher", "Rumark")
                .context("failed to resolve the Rumark config directory")?;
            dirs.config_dir().to_path_buf()
        };
        Ok(Self { root })
    }

    /// 从调用方传入的根目录构造配置目录集（仅测试用）。
    #[cfg(test)]
    pub(crate) fn from_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 返回语言包目录。
    pub(crate) fn languages_dir(&self) -> PathBuf {
        self.root.join("languages")
    }

    /// 返回主题包目录。
    pub(crate) fn themes_dir(&self) -> PathBuf {
        self.root.join("themes")
    }

    /// 返回最近文件历史记录文件路径。
    pub(crate) fn history_file(&self) -> PathBuf {
        self.root.join(".history")
    }

    /// 返回应用配置文件路径。
    pub(crate) fn app_config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// 返回更新包落地目录（下载的可执行文件 `.new` 放这里）。
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub(crate) fn updates_dir(&self) -> PathBuf {
        self.root.join("update")
    }

    /// 返回自动保存草稿目录（异常退出后的恢复来源）。
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub(crate) fn drafts_dir(&self) -> PathBuf {
        self.root.join("drafts")
    }

    /// 返回自动保存会话标记文件路径。
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub(crate) fn session_file(&self) -> PathBuf {
        self.root.join("session.json")
    }

    /// 返回单实例激活请求文件路径（按进程 pid 命名，避免快速连续启动互相覆盖）。
    #[cfg_attr(
        any(target_family = "wasm", not(feature = "gui"), target_os = "android"),
        allow(dead_code)
    )]
    pub(crate) fn activate_request_file(&self, pid: u32) -> PathBuf {
        self.root.join(format!("activate-request-{pid}.json"))
    }

    /// 返回配置根目录（用于枚举待处理的激活请求）。
    #[cfg_attr(
        any(target_family = "wasm", not(feature = "gui"), target_os = "android"),
        allow(dead_code)
    )]
    pub(crate) fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// 返回保存点版本快照目录（按文档分桶）。
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub(crate) fn snapshots_dir(&self) -> PathBuf {
        self.root.join("snapshots")
    }

    /// 返回控制通道发现文件路径（监听地址与密钥）。
    #[cfg_attr(
        any(target_family = "wasm", not(feature = "automation")),
        allow(dead_code)
    )]
    pub(crate) fn control_channel_file(&self) -> PathBuf {
        self.root.join("control-channel.json")
    }
}

/// 最近文件历史防抖落盘间隔：连续记录（启动恢复、保存、切换文件）合并成一次写盘。
const RECENT_WRITE_DEBOUNCE: Duration = Duration::from_millis(250);

/// 最近文件历史的内存状态：缓存最新列表，并记录是否还有未落盘的修改。
struct RecentHistoryState {
    entries: Option<Vec<PathBuf>>,
    dirty: bool,
    /// 防抖期限：到点前再次记录会顺延，最终只写最后一次快照。
    deadline: Instant,
}

/// 最近文件历史存储：内存缓存 + 防抖后台写盘。
///
/// 打开/保存文件时同步重写历史文件会在 UI 线程上做整轮读盘、规范化与
/// `sync_all` 原子写；连续操作（启动恢复后立刻保存、依次打开多个文件）
/// 还会各写一遍。这里把记录合并到内存，稍后由后台线程按防抖期限一次落盘；
/// 删除/清空是低频显式操作，仍立即写盘以保持测试与菜单状态同步。
struct RecentHistoryStore {
    dirs: RumarkConfigDirs,
    state: Mutex<RecentHistoryState>,
    wake: Condvar,
    #[cfg(test)]
    write_count: std::sync::atomic::AtomicUsize,
}

/// 锁定最近文件状态：后台线程异常终止导致的锁中毒不影响后续读写。
fn lock_recent_state(state: &Mutex<RecentHistoryState>) -> MutexGuard<'_, RecentHistoryState> {
    state.lock().unwrap_or_else(|err| err.into_inner())
}

impl RecentHistoryStore {
    fn new(dirs: RumarkConfigDirs) -> Self {
        Self {
            dirs,
            state: Mutex::new(RecentHistoryState {
                entries: None,
                dirty: false,
                deadline: Instant::now(),
            }),
            wake: Condvar::new(),
            #[cfg(test)]
            write_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// 读取最近文件（优先返回内存中尚未落盘的修改）。
    fn entries(&self) -> anyhow::Result<Vec<PathBuf>> {
        let mut state = lock_recent_state(&self.state);
        if let Some(entries) = state.entries.as_ref() {
            return Ok(entries.clone());
        }
        let entries = read_recent_files_with_dirs(&self.dirs)?;
        state.entries = Some(entries.clone());
        Ok(entries)
    }

    /// 记录最近打开的文件：只更新内存并安排防抖写盘。
    fn record(&self, path: &Path) -> anyhow::Result<Vec<PathBuf>> {
        if path.to_string_lossy().trim().is_empty() {
            bail!("recent file path cannot be empty");
        }
        let mut state = lock_recent_state(&self.state);
        let mut entries = match state.entries.take() {
            Some(entries) => entries,
            None => read_recent_files_with_dirs(&self.dirs)?,
        };
        if is_recordable_recent_file_path(path) {
            let target_key = recent_path_key(path);
            entries.retain(|existing| recent_path_key(existing) != target_key);
            entries.insert(0, path.to_path_buf());
            entries.truncate(RECENT_LIMIT);
            state.dirty = true;
            state.deadline = Instant::now() + RECENT_WRITE_DEBOUNCE;
        }
        state.entries = Some(entries.clone());
        if state.dirty {
            self.wake.notify_one();
        }
        Ok(entries)
    }

    /// 从历史记录中移除指定文件并立即写盘。
    fn remove(&self, path: &Path) -> anyhow::Result<Vec<PathBuf>> {
        let mut state = lock_recent_state(&self.state);
        let entries = match state.entries.clone() {
            Some(entries) => entries,
            None => read_recent_files_with_dirs(&self.dirs)?,
        };
        let target_key = recent_path_key(path);
        let entries: Vec<PathBuf> = entries
            .into_iter()
            .filter(|existing| recent_path_key(existing) != target_key)
            .collect();
        self.persist(&entries)?;
        state.entries = Some(entries.clone());
        state.dirty = false;
        Ok(entries)
    }

    /// 清空历史记录并立即写盘。
    fn clear(&self) -> anyhow::Result<()> {
        let mut state = lock_recent_state(&self.state);
        self.persist(&[])?;
        state.entries = Some(Vec::new());
        state.dirty = false;
        Ok(())
    }

    /// 立即把未落盘的修改写盘（退出前调用，避免防抖窗口内的记录丢失）。
    fn flush(&self) -> anyhow::Result<()> {
        let mut state = lock_recent_state(&self.state);
        if !state.dirty {
            return Ok(());
        }
        let entries = state.entries.clone().unwrap_or_default();
        self.persist(&entries)?;
        state.dirty = false;
        Ok(())
    }

    /// 写盘并记录调用次数（测试用于确认防抖合并）。
    fn persist(&self, entries: &[PathBuf]) -> anyhow::Result<()> {
        #[cfg(test)]
        self.write_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        write_recent_files_with_dirs(entries, &self.dirs)
    }

    /// 启动后台写盘线程：按防抖期限合并连续修改，只写最后一次快照。
    fn spawn_writer(self: Arc<Self>) {
        let _ = std::thread::Builder::new()
            .name("rumark-recent-history".into())
            .spawn(move || self.run_writer());
    }

    fn run_writer(self: Arc<Self>) {
        let mut state = lock_recent_state(&self.state);
        loop {
            if !state.dirty {
                state = self.wake.wait(state).unwrap_or_else(|err| err.into_inner());
                continue;
            }
            let now = Instant::now();
            if now < state.deadline {
                let timeout = state.deadline.saturating_duration_since(now);
                let (guard, _) = self
                    .wake
                    .wait_timeout(state, timeout)
                    .unwrap_or_else(|err| err.into_inner());
                state = guard;
                continue;
            }
            let entries = state.entries.clone().unwrap_or_default();
            state.dirty = false;
            drop(state);
            if let Err(err) = self.persist(&entries) {
                // 后台写盘失败不打断交互：留痕即可，下一次修改会再次尝试。
                eprintln!("failed to persist recent files: {err:#}");
            }
            state = lock_recent_state(&self.state);
        }
    }
}

/// 进程级最近文件存储与后台写盘线程（首次使用时惰性创建）。
static RECENT_STORE: OnceLock<Arc<RecentHistoryStore>> = OnceLock::new();
static RECENT_WRITER_STARTED: Once = Once::new();

/// 取进程级最近文件存储，首次调用时解析系统配置目录并启动后台写盘线程。
fn recent_history_store() -> anyhow::Result<Arc<RecentHistoryStore>> {
    if let Some(store) = RECENT_STORE.get() {
        return Ok(store.clone());
    }
    let dirs = RumarkConfigDirs::from_system()?;
    let store = RECENT_STORE
        .get_or_init(|| Arc::new(RecentHistoryStore::new(dirs)))
        .clone();
    RECENT_WRITER_STARTED.call_once(|| store.clone().spawn_writer());
    Ok(store)
}

/// 读取最近文件历史记录（含尚未落盘的最新记录）。
pub(crate) fn read_recent_files() -> anyhow::Result<Vec<PathBuf>> {
    recent_history_store()?.entries()
}

/// 记录最近打开的文件并刷新历史（写盘由后台按防抖合并）。
pub(crate) fn record_recent_file(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
    recent_history_store()?.record(path)
}

/// 从历史记录中移除指定文件（立即写盘）。
pub(crate) fn remove_recent_file(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
    recent_history_store()?.remove(path)
}

/// 清空最近文件历史（立即写盘）。
pub(crate) fn clear_recent_files() -> anyhow::Result<()> {
    recent_history_store()?.clear()
}

/// 把尚未落盘的最近文件修改写盘（应用退出前调用）。
pub(crate) fn flush_recent_files() {
    let Some(store) = RECENT_STORE.get() else {
        return;
    };
    if let Err(err) = store.flush() {
        eprintln!("failed to persist recent files: {err:#}");
    }
}

/// 用指定目录集读取最近文件历史。
pub(crate) fn read_recent_files_with_dirs(dirs: &RumarkConfigDirs) -> anyhow::Result<Vec<PathBuf>> {
    let path = dirs.history_file();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read '{}'", path.display()));
        }
    };

    Ok(normalize_recent_files(text.lines().map(PathBuf::from)))
}

/// 用指定目录集记录最近文件。
#[cfg(test)]
pub(crate) fn record_recent_file_with_dirs(
    path: &Path,
    dirs: &RumarkConfigDirs,
) -> anyhow::Result<Vec<PathBuf>> {
    if path.to_string_lossy().trim().is_empty() {
        bail!("recent file path cannot be empty");
    }
    if !is_recordable_recent_file_path(path) {
        return read_recent_files_with_dirs(dirs);
    }

    let mut paths = read_recent_files_with_dirs(dirs)?;
    let path = path.to_path_buf();
    let target_key = recent_path_key(&path);
    paths.retain(|existing| recent_path_key(existing) != target_key);
    paths.insert(0, path);
    paths.truncate(RECENT_LIMIT);
    write_recent_files_with_dirs(&paths, dirs)?;
    Ok(paths)
}

/// 用指定目录集移除最近文件。
#[cfg(test)]
pub(crate) fn remove_recent_file_with_dirs(
    path: &Path,
    dirs: &RumarkConfigDirs,
) -> anyhow::Result<Vec<PathBuf>> {
    let mut paths = read_recent_files_with_dirs(dirs)?;
    let target_key = recent_path_key(path);
    paths.retain(|existing| recent_path_key(existing) != target_key);
    write_recent_files_with_dirs(&paths, dirs)?;
    Ok(paths)
}

/// 用指定目录集清空最近文件历史。
#[cfg(test)]
pub(crate) fn clear_recent_files_with_dirs(dirs: &RumarkConfigDirs) -> anyhow::Result<()> {
    write_recent_files_with_dirs(&[], dirs)
}

/// 将最近文件列表写回历史文件。
fn write_recent_files_with_dirs(paths: &[PathBuf], dirs: &RumarkConfigDirs) -> anyhow::Result<()> {
    let history_file = dirs.history_file();
    let normalized = normalize_recent_files(paths.iter().cloned());
    if normalized.is_empty() {
        match std::fs::remove_file(&history_file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to remove '{}'", history_file.display()));
            }
        }
        return Ok(());
    }

    let mut content = String::new();
    for path in normalized {
        content.push_str(&path.to_string_lossy());
        content.push('\n');
    }
    crate::atomic_file::write_text(&history_file, &content)
        .with_context(|| format!("failed to write '{}'", history_file.display()))
}

/// 规范化最近文件列表（去空去重并截断）。
fn normalize_recent_files(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut normalized: Vec<PathBuf> = Vec::new();
    // 每条路径只算一次比较键：原来与已保留项两两比对会让 canonicalize
    // 变成 O(N²) 次系统调用，打开文件时逐条卡在磁盘 IO 上。
    let mut seen: HashSet<String> = HashSet::new();
    for path in paths {
        let text = path.to_string_lossy();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !is_recordable_recent_file_path(&path) {
            continue;
        }
        if !seen.insert(recent_path_key(&path)) {
            continue;
        }
        normalized.push(path);
        if normalized.len() == RECENT_LIMIT {
            break;
        }
    }
    normalized
}

/// 判断路径是否值得记入最近文件。
fn is_recordable_recent_file_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if text.trim().is_empty() {
        return false;
    }

    !(is_inside_system_temp_dir(path) && has_rumark_temp_fixture_name(path))
}

/// 判断路径是否位于系统临时目录内。
fn is_inside_system_temp_dir(path: &Path) -> bool {
    let temp_dir = std::env::temp_dir();
    if cfg!(windows) {
        let path_text = normalize_windows_path_text(path);
        let mut temp_text = normalize_windows_path_text(&temp_dir);
        if !temp_text.ends_with('\\') {
            temp_text.push('\\');
        }
        return path_text.starts_with(&temp_text);
    }

    path.starts_with(temp_dir)
}

/// 规范化 Windows 路径文本以便比较。
fn normalize_windows_path_text(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// 判断是否为测试用的临时文件名称。
fn has_rumark_temp_fixture_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| {
            let name = name.to_ascii_lowercase();
            name.starts_with("rumark-drop-")
        })
        .unwrap_or(false)
}

/// 计算用于去重的路径比较键。
///
/// 同一文件可能以不同写法被记录（相对/绝对、`.`/`..` 段、Windows 的 `/` 与 `\`、
/// 长路径前缀 `\\?\`、大小写等），逐字比较字符串会留下重复项。已存在的路径先做
/// 规范化解析，失败时退回原路径；仅在比较时使用，不改写历史文件里保存的原始写法。
fn recent_path_key(path: &Path) -> String {
    #[cfg(test)]
    RECENT_PATH_KEY_CALLS.with(|count| count.set(count.get() + 1));
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if cfg!(windows) {
        let text = resolved.to_string_lossy().replace('\\', "/");
        let text = text.strip_prefix("//?/").unwrap_or(&text);
        text.to_ascii_lowercase()
    } else {
        resolved.to_string_lossy().into_owned()
    }
}

/// 判断是否为受支持的配置文件扩展名。
pub(crate) fn is_supported_config_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            extension.eq_ignore_ascii_case("json") || extension.eq_ignore_ascii_case("jsonc")
        })
        .unwrap_or(false)
}

/// 读取 JSON 或 JSONC 配置文件。
pub(crate) fn read_json_or_jsonc(path: &Path) -> anyhow::Result<Value> {
    if !is_supported_config_file(path) {
        bail!("configuration files must use the .json or .jsonc extension");
    }

    let text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read '{}'", path.display()))?;
    let parsed = if path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.eq_ignore_ascii_case("jsonc"))
        .unwrap_or(false)
    {
        parse_jsonc(&text)?
    } else {
        serde_json::from_str(&text)?
    };
    Ok(parsed)
}

/// 解析 JSONC 文本为 JSON 值。
pub(crate) fn parse_jsonc(text: &str) -> anyhow::Result<Value> {
    let stripped = remove_jsonc_comments(text)?;
    Ok(serde_json::from_str(&stripped)?)
}

/// 剥离 JSONC 文本中的注释。
pub(crate) fn remove_jsonc_comments(input: &str) -> anyhow::Result<String> {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_string {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if ch == '"' {
            in_string = true;
            output.push(ch);
            continue;
        }

        if ch == '/' {
            match chars.peek().copied() {
                Some('/') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == '\n' {
                            output.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    let mut closed = false;
                    let mut previous = '\0';
                    for next in chars.by_ref() {
                        if next == '\n' {
                            output.push('\n');
                        }
                        if previous == '*' && next == '/' {
                            closed = true;
                            break;
                        }
                        previous = next;
                    }
                    if !closed {
                        bail!("unterminated block comment in JSONC file");
                    }
                    continue;
                }
                _ => {}
            }
        }

        output.push(ch);
    }

    Ok(output)
}

/// 清洗配置文件名中的非法字符。
pub(crate) fn sanitize_config_stem(value: &str) -> String {
    let mut output = String::new();
    let mut last_was_separator = false;
    for ch in value.trim().chars() {
        if ch.is_whitespace() {
            if !last_was_separator && !output.is_empty() {
                output.push('_');
                last_was_separator = true;
            }
        } else if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            output.push(ch);
            last_was_separator = false;
        }
    }

    let output = output.trim_matches(['_', '.']).to_string();
    if output.is_empty() {
        "custom".into()
    } else {
        output
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RECENT_LIMIT, RumarkConfigDirs, clear_recent_files_with_dirs, normalize_recent_files,
        parse_jsonc, read_recent_files_with_dirs, record_recent_file_with_dirs,
        remove_jsonc_comments, remove_recent_file_with_dirs, sanitize_config_stem,
        take_recent_path_key_calls,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn jsonc_comments_are_stripped_without_touching_strings() {
        let text = r#"
        {
            // line comment
            "url": "https://example.com/a//b",
            "text": "/* not a comment */",
            /* block comment */
            "value": 1
        }
        "#;

        let parsed = parse_jsonc(text).expect("jsonc should parse");
        assert_eq!(parsed["url"], "https://example.com/a//b");
        assert_eq!(parsed["text"], "/* not a comment */");
        assert_eq!(parsed["value"], 1);
        assert!(remove_jsonc_comments(text).is_ok());
    }

    #[test]
    fn config_file_stems_are_sanitized() {
        assert_eq!(sanitize_config_stem("My Theme / Blue"), "My_Theme_Blue");
        assert_eq!(sanitize_config_stem("  ...  "), "custom");
    }

    #[test]
    fn missing_recent_history_file_returns_empty_list() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);

        assert!(read_recent_files_with_dirs(&dirs).unwrap().is_empty());
        assert!(!dirs.history_file().exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn empty_recent_history_write_does_not_create_file() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);

        super::write_recent_files_with_dirs(&[], &dirs).unwrap();

        assert!(!dirs.history_file().exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn blank_recent_file_path_is_rejected() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);

        assert!(record_recent_file_with_dirs(Path::new("   "), &dirs).is_err());
        assert!(!dirs.history_file().exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recent_history_filters_empty_lines_and_deduplicates() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            dirs.history_file(),
            "  \nC:\\one.md\n\nC:\\two.md\nC:\\one.md\n",
        )
        .unwrap();

        let paths = read_recent_files_with_dirs(&dirs).unwrap();
        assert_eq!(
            paths,
            vec![PathBuf::from("C:\\one.md"), PathBuf::from("C:\\two.md")]
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recent_history_filters_legacy_rumark_temp_fixture_paths() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        let fixture_path = std::env::temp_dir().join(format!(
            "rumark-drop-save-replace-{}-123.md",
            std::process::id()
        ));
        let real_path = PathBuf::from("C:\\notes\\real.md");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            dirs.history_file(),
            format!("{}\n{}\n", fixture_path.display(), real_path.display()),
        )
        .unwrap();

        let paths = read_recent_files_with_dirs(&dirs).unwrap();
        assert_eq!(paths, vec![real_path]);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recording_rumark_temp_fixture_path_is_noop() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        let fixture_path = std::env::temp_dir().join(format!(
            "rumark-drop-dirty-discard-{}-123.md",
            std::process::id()
        ));

        assert!(
            record_recent_file_with_dirs(&fixture_path, &dirs)
                .unwrap()
                .is_empty()
        );
        assert!(!dirs.history_file().exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ordinary_temp_markdown_file_can_still_be_recorded() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        let path = std::env::temp_dir().join(format!("manual-note-{}.md", std::process::id()));

        let paths = record_recent_file_with_dirs(&path, &dirs).unwrap();

        assert_eq!(paths, vec![path]);
        assert!(dirs.history_file().exists());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn normalizing_recent_files_canonicalizes_each_path_once() {
        // 旧实现与已保留项两两比对，N 条路径要做 O(N²) 次 canonicalize。
        let paths: Vec<PathBuf> = (0..RECENT_LIMIT * 2)
            .map(|index| PathBuf::from(format!("D:/docs/note-{index}.md")))
            .collect();
        let _ = take_recent_path_key_calls();
        let normalized = normalize_recent_files(paths);
        let calls = take_recent_path_key_calls();
        assert_eq!(normalized.len(), RECENT_LIMIT);
        assert_eq!(calls, RECENT_LIMIT, "每条候选路径只应解析一次比较键");
    }

    #[test]
    fn recording_recent_file_moves_it_to_front_and_truncates() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);

        for index in 0..(RECENT_LIMIT + 2) {
            record_recent_file_with_dirs(&PathBuf::from(format!("file-{index}.md")), &dirs)
                .unwrap();
        }
        record_recent_file_with_dirs(&PathBuf::from("file-3.md"), &dirs).unwrap();

        let paths = read_recent_files_with_dirs(&dirs).unwrap();
        assert_eq!(paths.len(), RECENT_LIMIT);
        assert_eq!(paths[0], PathBuf::from("file-3.md"));
        assert_eq!(
            paths
                .iter()
                .filter(|path| path.as_path() == Path::new("file-3.md"))
                .count(),
            1
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn removing_recent_file_persists_history_without_it() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        record_recent_file_with_dirs(&PathBuf::from("one.md"), &dirs).unwrap();
        record_recent_file_with_dirs(&PathBuf::from("two.md"), &dirs).unwrap();

        let paths = remove_recent_file_with_dirs(&PathBuf::from("one.md"), &dirs).unwrap();

        assert_eq!(paths, vec![PathBuf::from("two.md")]);
        assert_eq!(
            read_recent_files_with_dirs(&dirs).unwrap(),
            vec![PathBuf::from("two.md")]
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn removing_last_recent_file_deletes_history_file() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        let path = PathBuf::from("only.md");
        record_recent_file_with_dirs(&path, &dirs).unwrap();
        assert!(dirs.history_file().exists());

        let paths = remove_recent_file_with_dirs(&path, &dirs).unwrap();

        assert!(paths.is_empty());
        assert!(!dirs.history_file().exists());
        assert!(read_recent_files_with_dirs(&dirs).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clearing_recent_history_removes_the_history_file() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        record_recent_file_with_dirs(&PathBuf::from("one.md"), &dirs).unwrap();
        assert!(dirs.history_file().exists());

        clear_recent_files_with_dirs(&dirs).unwrap();

        assert!(!dirs.history_file().exists());
        assert!(read_recent_files_with_dirs(&dirs).unwrap().is_empty());
        // 再次清空应保持幂等（历史文件已不存在）。
        clear_recent_files_with_dirs(&dirs).unwrap();

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn debounced_record_keeps_entries_in_memory_until_flush() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        let store = super::RecentHistoryStore::new(dirs.clone());

        store.record(Path::new("one.md")).unwrap();
        store.record(Path::new("two.md")).unwrap();
        store.record(Path::new("one.md")).unwrap();

        // 防抖窗口内不落盘，但内存读取已能看到最新顺序。
        assert!(!dirs.history_file().exists());
        assert_eq!(
            store.entries().unwrap(),
            vec![PathBuf::from("one.md"), PathBuf::from("two.md")]
        );

        store.flush().unwrap();
        assert_eq!(
            read_recent_files_with_dirs(&dirs).unwrap(),
            vec![PathBuf::from("one.md"), PathBuf::from("two.md")]
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn background_writer_coalesces_rapid_records() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        let store = std::sync::Arc::new(super::RecentHistoryStore::new(dirs.clone()));
        store.clone().spawn_writer();

        store.record(Path::new("one.md")).unwrap();
        store.record(Path::new("two.md")).unwrap();
        store.record(Path::new("three.md")).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !dirs.history_file().exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(dirs.history_file().exists(), "防抖到期后应落盘");
        // 再等一小段确认没有补写：三条记录合并成一次写盘。
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(
            store.write_count.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            read_recent_files_with_dirs(&dirs).unwrap(),
            vec![
                PathBuf::from("three.md"),
                PathBuf::from("two.md"),
                PathBuf::from("one.md"),
            ]
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn remove_and_clear_persist_immediately() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        let store = super::RecentHistoryStore::new(dirs.clone());

        store.record(Path::new("one.md")).unwrap();
        store.record(Path::new("two.md")).unwrap();
        let remaining = store.remove(Path::new("one.md")).unwrap();
        assert_eq!(remaining, vec![PathBuf::from("two.md")]);
        assert_eq!(
            read_recent_files_with_dirs(&dirs).unwrap(),
            vec![PathBuf::from("two.md")]
        );

        store.record(Path::new("three.md")).unwrap();
        store.clear().unwrap();
        assert!(!dirs.history_file().exists());
        assert!(store.entries().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recent_history_deduplicates_equivalent_path_spellings() {
        let root = std::env::temp_dir().join(format!("rumark-config-{}", uuid::Uuid::new_v4()));
        let dirs = RumarkConfigDirs::from_root(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("notes.md");
        std::fs::write(&file, "note").unwrap();
        let canonical = file.canonicalize().unwrap();
        let canonical_text = canonical.display().to_string();

        // 同一文件的另一种写法：Windows 换用正斜杠；其他平台插入 `.` 段。
        #[cfg(windows)]
        let alternate_text = canonical_text.replace('\\', "/");
        #[cfg(not(windows))]
        let alternate_text = format!("{}/./notes.md", canonical.parent().unwrap().display());
        assert_ne!(
            canonical_text, alternate_text,
            "两种写法文本应不同，否则测试失去意义"
        );

        std::fs::write(
            dirs.history_file(),
            format!("{canonical_text}\n{alternate_text}\n"),
        )
        .unwrap();

        let paths = read_recent_files_with_dirs(&dirs).unwrap();
        assert_eq!(paths.len(), 1, "同一文件的两种写法应去重：{paths:?}");

        let _ = std::fs::remove_dir_all(root);
    }
}
