//! 桌面自动保存草稿与崩溃恢复。
//!
//! 编辑停顿后把当前文档序列化文本写入应用私有 `drafts/` 目录，
//! 保存成功或主动放弃时删除对应草稿；进程启动时写会话标记，
//! 正常退出清除标记与草稿。若下次启动发现标记仍在（上次崩溃 / 被强杀），
//! 就提示用户恢复残留草稿。草稿只落私有目录，绝不覆盖用户原文件。

// 会话标记与草稿枚举/清理只在 GUI 启动恢复流程调用；最小构建与 TUI 仅用写盘/删除。
#![cfg_attr(any(not(feature = "gui"), target_os = "android"), allow(dead_code))]

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rgpui::{AsyncApp, Context, WeakEntity};
use serde::{Deserialize, Serialize};

use crate::atomic_file;
use crate::components::update_entity_forgiving;
use crate::config::RumarkConfigDirs;

use super::Editor;

/// 编辑停顿多久后把草稿落盘（防抖，避免每次击键都写盘）。
const DRAFT_DEBOUNCE: Duration = Duration::from_secs(3);

/// 草稿文件格式版本号，便于将来兼容演进。
const DRAFT_VERSION: u32 = 1;

/// 单份草稿记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DraftRecord {
    version: u32,
    pub(crate) draft_id: String,
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) content: String,
    saved_at: u64,
}

/// 会话标记：记录本次运行的进程号与启动时间戳。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SessionMarker {
    pid: u32,
    started_at: u64,
}

/// 启动会话判定的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionStart {
    /// 干净启动：上次正常退出，可静默清理残留草稿。
    Clean,
    /// 异常退出：标记对应的进程已不存在，且有草稿待提示恢复。
    Unclean,
    /// 已有实例仍在运行：单实例锁被绕过（权限级别/会话隔离等），
    /// 既不能提示恢复，也不能清掉另一个实例正在编辑的草稿。
    Concurrent,
}

/// 当前 Unix 秒时间戳；时钟异常早于纪元时取 0。
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// 草稿目录路径。
fn drafts_dir(dirs: &RumarkConfigDirs) -> PathBuf {
    dirs.drafts_dir()
}

/// 当前进程是否持有活动会话标记（用于判断草稿任务是否应写盘）。
fn session_active(dirs: &RumarkConfigDirs) -> bool {
    read_session_marker(dirs).is_some_and(|marker| marker.pid == std::process::id())
}

/// 读取会话标记；格式损坏时视为不存在。
fn read_session_marker(dirs: &RumarkConfigDirs) -> Option<SessionMarker> {
    std::fs::read_to_string(session_file(dirs))
        .ok()
        .and_then(|text| serde_json::from_str::<SessionMarker>(&text).ok())
}

/// 判断标记里的进程是否仍在运行。
///
/// 单实例锁可能因权限级别、Windows 会话隔离等原因被绕过；此时不能仅凭
/// `session.json` 存在就判断「上次异常退出」，必须核实 PID 确实已退出。
fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT,
        };
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        };

        // 必须带 SYNCHRONIZE 才能 WaitForSingleObject，否则打开成功后等待会以
        // WAIT_FAILED 失败，把仍在运行的进程误判为已退出。
        // SAFETY: 仅打开由 pid 指定的进程句柄，成功后立即关闭。
        let Ok(handle) = (unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        }) else {
            // 受保护进程（如 System 或更高完整性级别的另一实例）会返回拒绝访问，
            // 说明进程确实存在；只有其它错误才视为已退出。
            return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
        };
        let alive = unsafe { WaitForSingleObject(handle, 0) == WAIT_TIMEOUT };
        unsafe {
            let _ = CloseHandle(handle);
        }
        alive
    }
    #[cfg(unix)]
    {
        // SAFETY: kill(pid, 0) 只做存在性探测，不发送任何信号。
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// 会话标记文件路径。
pub(super) fn session_file(dirs: &RumarkConfigDirs) -> PathBuf {
    dirs.session_file()
}

/// 由草稿实例 id 生成安全的文件名。
///
/// 只保留 ASCII 字母数字、`-` 与 `_`，避免路径穿越或非法字符；
/// 清洗后为空则返回 `None`，调用方据此拒绝写入。
pub(super) fn draft_file_name(id: &str) -> Option<String> {
    let cleaned: String = id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .collect();
    (!cleaned.is_empty()).then_some(format!("{cleaned}.json"))
}

/// 草稿落盘路径。
fn draft_path(dirs: &RumarkConfigDirs, draft_id: &str) -> Option<PathBuf> {
    draft_file_name(draft_id).map(|name| drafts_dir(dirs).join(name))
}

/// 写入（覆盖）一份草稿。
pub(super) fn write_draft(
    dirs: &RumarkConfigDirs,
    draft_id: &str,
    source_path: Option<PathBuf>,
    content: String,
) -> anyhow::Result<()> {
    let path = draft_path(dirs, draft_id)
        .ok_or_else(|| anyhow::anyhow!("invalid draft id: {draft_id:?}"))?;
    let record = DraftRecord {
        version: DRAFT_VERSION,
        draft_id: draft_id.to_string(),
        source_path,
        content,
        saved_at: unix_now(),
    };
    let json = serde_json::to_string(&record)?;
    atomic_file::write_text(&path, &json)?;
    Ok(())
}

/// 读取所有草稿，按保存时间倒序排列；损坏或版本不符的文件静默跳过。
pub(crate) fn read_drafts(dirs: &RumarkConfigDirs) -> Vec<DraftRecord> {
    let Ok(entries) = std::fs::read_dir(drafts_dir(dirs)) else {
        return Vec::new();
    };
    let mut drafts: Vec<DraftRecord> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<DraftRecord>(&text).ok())
        .filter(|record| record.version == DRAFT_VERSION)
        .collect();
    drafts.sort_by(|a, b| {
        b.saved_at
            .cmp(&a.saved_at)
            .then(a.draft_id.cmp(&b.draft_id))
    });
    drafts
}

/// 删除单份草稿（不存在时静默忽略）。
pub(super) fn remove_draft(dirs: &RumarkConfigDirs, draft_id: &str) {
    if let Some(path) = draft_path(dirs, draft_id) {
        let _ = std::fs::remove_file(path);
    }
}

/// 清空全部草稿文件（不动目录本身）。
pub(crate) fn clear_drafts(dirs: &RumarkConfigDirs) {
    let Ok(entries) = std::fs::read_dir(drafts_dir(dirs)) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|ext| ext == "json") {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 标记本次会话开始，返回上次会话的状态。
///
/// 上次正常退出会删除会话标记；若标记仍在但对应 PID 已退出，说明上次崩溃或被强杀。
/// 若标记对应 PID 仍活着，说明另一个实例仍在运行，此时不覆盖标记、也不碰草稿，
/// 避免把并行实例误判成异常退出。
pub(crate) fn begin_session(dirs: &RumarkConfigDirs) -> anyhow::Result<SessionStart> {
    let start = match read_session_marker(dirs) {
        Some(marker) if pid_is_alive(marker.pid) => return Ok(SessionStart::Concurrent),
        Some(_) => SessionStart::Unclean,
        None => SessionStart::Clean,
    };
    let marker = SessionMarker {
        pid: std::process::id(),
        started_at: unix_now(),
    };
    atomic_file::write_text(&session_file(dirs), &serde_json::to_string(&marker)?)?;
    Ok(start)
}

/// 正常退出：只清除属于本进程的会话标记与草稿。
///
/// 若标记已被另一个实例接管，则不删除标记、也不清草稿，避免多实例互相干扰。
pub(crate) fn end_session(dirs: &RumarkConfigDirs) {
    if !session_active(dirs) {
        return;
    }
    let _ = std::fs::remove_file(session_file(dirs));
    clear_drafts(dirs);
}

/// 从目录读取并判断草稿是否可读（测试辅助）。
#[cfg(test)]
fn read_draft_map(dirs: &RumarkConfigDirs) -> std::collections::BTreeMap<String, String> {
    read_drafts(dirs)
        .into_iter()
        .map(|record| (record.draft_id, record.content))
        .collect()
}

impl Editor {
    /// 文档变脏后安排防抖草稿写盘。
    ///
    /// 只有本进程已通过 `begin_session` 标记会话（真实运行）时才写草稿，
    /// 避免单元测试或临时工具往用户配置目录落盘。写入带代数校验，
    /// 期间若已保存或再次编辑，旧任务会自行作废。
    pub(super) fn schedule_draft_save(&mut self, cx: &mut Context<Self>) {
        let Some(dirs) = RumarkConfigDirs::from_system().ok().filter(session_active) else {
            return;
        };
        self.draft_generation = self.draft_generation.wrapping_add(1);
        let generation = self.draft_generation;
        let draft_id = self.draft_id.clone();
        let weak = cx.entity().downgrade();
        self.draft_task = Some(cx.spawn(
            async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(DRAFT_DEBOUNCE).await;
                let snapshot = update_entity_forgiving(&weak, cx, |this, cx| {
                    if this.draft_generation != generation || !this.document_dirty {
                        return None;
                    }
                    Some((this.serialized_document_text(cx), this.file_path.clone()))
                });
                let Some(Ok(Some((content, source_path)))) = snapshot else {
                    return;
                };
                let result = cx
                    .background_executor()
                    .clone()
                    .spawn(async move { write_draft(&dirs, &draft_id, source_path, content) })
                    .await;
                if result.is_err() {
                    eprintln!("failed to write autosave draft: {result:?}");
                }
            },
        ));
    }

    /// 作废尚未落盘的草稿写盘任务（保存成功或放弃修改时调用）。
    pub(super) fn cancel_draft_save(&mut self) {
        self.draft_generation = self.draft_generation.wrapping_add(1);
        self.draft_task = None;
    }

    /// 后台删除本窗口对应的草稿文件。
    pub(super) fn clear_draft(&self, cx: &mut Context<Self>) {
        let Ok(dirs) = RumarkConfigDirs::from_system() else {
            return;
        };
        let draft_id = self.draft_id.clone();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let _ = cx
                .background_executor()
                .clone()
                .spawn(async move { remove_draft(&dirs, &draft_id) })
                .await;
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dirs(label: &str) -> RumarkConfigDirs {
        RumarkConfigDirs::from_root(
            std::env::temp_dir().join(format!("rumark-autosave-{label}-{}", uuid::Uuid::new_v4())),
        )
    }

    fn cleanup(dirs: &RumarkConfigDirs) {
        if let Some(parent) = session_file(dirs).parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    fn write_marker(dirs: &RumarkConfigDirs, pid: u32) {
        atomic_file::write_text(
            &session_file(dirs),
            &serde_json::to_string(&SessionMarker {
                pid,
                started_at: unix_now(),
            })
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn draft_file_name_sanitizes_and_rejects_empty() {
        assert_eq!(
            draft_file_name("abc-123_DEF").as_deref(),
            Some("abc-123_DEF.json")
        );
        assert_eq!(draft_file_name("../escape").as_deref(), Some("escape.json"));
        assert_eq!(draft_file_name("..."), None);
        assert_eq!(draft_file_name(""), None);
    }

    #[test]
    fn write_read_remove_draft_roundtrip() {
        let dirs = temp_dirs("roundtrip");
        let id = "draft-001";

        assert!(read_drafts(&dirs).is_empty());
        write_draft(
            &dirs,
            id,
            Some(PathBuf::from("notes.md")),
            "# 标题\n\n正文".into(),
        )
        .expect("write draft");
        let drafts = read_drafts(&dirs);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].draft_id, id);
        assert_eq!(drafts[0].source_path, Some(PathBuf::from("notes.md")));
        assert_eq!(drafts[0].content, "# 标题\n\n正文");
        assert_eq!(drafts[0].version, DRAFT_VERSION);

        // 覆盖写同一 id 不产生多份草稿。
        write_draft(&dirs, id, None, "改后内容".into()).expect("overwrite draft");
        assert_eq!(
            read_draft_map(&dirs).get(id).map(String::as_str),
            Some("改后内容")
        );

        remove_draft(&dirs, id);
        assert!(read_drafts(&dirs).is_empty());
        // 删除不存在的草稿不报错。
        remove_draft(&dirs, "missing");
        cleanup(&dirs);
    }

    #[test]
    fn read_drafts_sorts_by_recency_and_skips_corrupt_files() {
        let dirs = temp_dirs("sort");
        write_draft(&dirs, "older", None, "旧".into()).expect("older");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        write_draft(&dirs, "newer", None, "新".into()).expect("newer");

        // 放一份损坏的 JSON 与一份版本不符的记录，均应被忽略。
        std::fs::write(drafts_dir(&dirs).join("broken.json"), "{not json").unwrap();
        std::fs::write(
            drafts_dir(&dirs).join("future.json"),
            r#"{"version":999,"draft_id":"future","source_path":null,"content":"x","saved_at":9999999999}"#,
        )
        .unwrap();

        let drafts = read_drafts(&dirs);
        assert_eq!(drafts.len(), 2);
        assert_eq!(drafts[0].draft_id, "newer");
        assert_eq!(drafts[1].draft_id, "older");
        cleanup(&dirs);
    }

    #[test]
    fn session_marker_detects_unclean_exit_and_cleanup_clears_drafts() {
        let dirs = temp_dirs("session");
        // 首次启动：无残留标记。
        assert_eq!(
            begin_session(&dirs).expect("first begin"),
            SessionStart::Clean
        );
        write_draft(&dirs, "a", None, "草稿 A".into()).expect("draft a");

        // 正常退出：清标记与草稿，下次启动不提示恢复。
        end_session(&dirs);
        assert!(!session_file(&dirs).exists());
        assert!(read_drafts(&dirs).is_empty());
        assert_eq!(
            begin_session(&dirs).expect("clean begin"),
            SessionStart::Clean
        );

        // 异常退出（模拟进程崩溃：标记残留且 PID 已失效）。
        write_draft(&dirs, "b", None, "草稿 B".into()).expect("draft b");
        write_marker(&dirs, 0);
        assert_eq!(
            begin_session(&dirs).expect("unclean begin"),
            SessionStart::Unclean
        );
        assert_eq!(
            read_draft_map(&dirs).get("b").map(String::as_str),
            Some("草稿 B")
        );

        clear_drafts(&dirs);
        assert!(read_drafts(&dirs).is_empty());
        cleanup(&dirs);
    }

    #[test]
    fn concurrent_instance_does_not_steal_session_or_drafts() {
        // Windows 上 PID 4 是 System 进程，Unix 上 PID 1 是 init，均恒定存活。
        #[cfg(windows)]
        let other_live_pid = 4;
        #[cfg(unix)]
        let other_live_pid = 1;

        let dirs = temp_dirs("concurrent");
        write_marker(&dirs, other_live_pid);
        write_draft(&dirs, "live", None, "另一个实例的草稿".into()).expect("draft");

        // 另一个进程仍持有标记时，既不覆盖标记，也不把草稿判成异常退出。
        assert_eq!(
            begin_session(&dirs).expect("concurrent begin"),
            SessionStart::Concurrent
        );
        assert_eq!(
            read_session_marker(&dirs).map(|m| m.pid),
            Some(other_live_pid)
        );
        assert_eq!(
            read_draft_map(&dirs).get("live").map(String::as_str),
            Some("另一个实例的草稿")
        );
        assert!(!session_active(&dirs));

        // 非本进程持有的标记，end_session 不得删除标记或清草稿。
        end_session(&dirs);
        assert!(session_file(&dirs).exists());
        assert_eq!(read_drafts(&dirs).len(), 1);
        cleanup(&dirs);
    }

    #[test]
    fn write_draft_rejects_invalid_id() {
        let dirs = temp_dirs("invalid-id");
        assert!(write_draft(&dirs, "...", None, "x".into()).is_err());
        assert!(read_drafts(&dirs).is_empty());
        cleanup(&dirs);
    }
}
