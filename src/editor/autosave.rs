//! 桌面自动保存草稿与崩溃恢复。
//!
//! 编辑停顿后把当前文档序列化文本写入应用私有 `drafts/` 目录，
//! 保存成功或主动放弃时删除对应草稿；进程启动时写会话标记，
//! 正常退出清除标记与草稿。若下次启动发现标记仍在（上次崩溃 / 被强杀），
//! 就提示用户恢复残留草稿。草稿只落私有目录，绝不覆盖用户原文件。

// 会话标记与草稿枚举/清理只在 GUI 启动恢复流程调用；最小构建与 TUI 仅用写盘/删除。
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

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

/// 会话标记是否仍存在（用于判断草稿任务是否应写盘）。
fn session_active(dirs: &RumarkConfigDirs) -> bool {
    session_file(dirs).exists()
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

/// 标记本次会话开始，返回上次是否没有正常退出。
///
/// 上次正常退出会删除会话标记；因此启动时若标记仍在，说明上次崩溃或被强杀。
/// 无论上次状态如何，这里都会写入本次会话的标记。
pub(crate) fn begin_session(dirs: &RumarkConfigDirs) -> anyhow::Result<bool> {
    let path = session_file(dirs);
    let was_unclean = path.exists();
    let marker = SessionMarker {
        pid: std::process::id(),
        started_at: unix_now(),
    };
    atomic_file::write_text(&path, &serde_json::to_string(&marker)?)?;
    Ok(was_unclean)
}

/// 正常退出：清除会话标记与全部草稿。
pub(crate) fn end_session(dirs: &RumarkConfigDirs) {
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
        assert!(!begin_session(&dirs).expect("first begin"));
        write_draft(&dirs, "a", None, "草稿 A".into()).expect("draft a");

        // 正常退出：清标记与草稿，下次启动不提示恢复。
        end_session(&dirs);
        assert!(!session_file(&dirs).exists());
        assert!(read_drafts(&dirs).is_empty());
        assert!(!begin_session(&dirs).expect("clean begin"));

        // 异常退出（模拟进程崩溃：不调用 end_session）。
        write_draft(&dirs, "b", None, "草稿 B".into()).expect("draft b");
        assert!(begin_session(&dirs).expect("unclean begin"));
        assert_eq!(
            read_draft_map(&dirs).get("b").map(String::as_str),
            Some("草稿 B")
        );

        clear_drafts(&dirs);
        assert!(read_drafts(&dirs).is_empty());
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
