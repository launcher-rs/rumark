//! 文档保存与读取操作。
//!
//! 渲染模式把语义块树序列化回规范 Markdown；
//! 源码模式直接写原始缓冲区，以保留字面分隔符。
//! 读取侧统一走 [`read_markdown_file`]，负责 BOM 与非 UTF-8 判定。

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use rgpui::*;

use super::{BusyOperation, Editor};
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
use crate::export::ExportFormat;
use crate::i18n::{I18nManager, I18nSnapshot};

/// Android 系统剪贴板的 `write_to_clipboard` 只写纯文本，这里直接调应用内
/// `RgpuiClipboard.setHtml` 写入同时声明 `text/html` 与 `text/plain` 的 ClipData，
/// 让公众号/知乎等编辑器粘贴时拿到排版好的 HTML，同时兼容先检查纯文本 MIME
/// 的粘贴入口。失败时返回 false，由调用方回退到框架剪贴板。
/// 今日头条手机版例外：只消费 `text/plain`，见 `prompt_toutiao_mobile_unsupported`。
#[cfg(target_os = "android")]
fn write_android_html_clipboard(html: &str, plain_text: &str) -> bool {
    use jni::{jni_sig, jni_str, objects::JValue};

    let result = rgpui_android::bridge::with_env(|env| {
        let activity = rgpui_android::bridge::activity(env)?;
        let plain = env.new_string(plain_text).map_err(|err| err.to_string())?;
        let html = env.new_string(html).map_err(|err| err.to_string())?;
        env.call_static_method(
            jni_str!("launcher/rgpui/RgpuiClipboard"),
            jni_str!("setHtml"),
            jni_sig!("(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Object(&activity),
                JValue::Object(&plain),
                JValue::Object(&html),
            ],
        )
        .map_err(|err| {
            env.exception_clear();
            err.to_string()
        })?;
        Ok(())
    });
    if let Err(err) = result {
        log::error!("rumark: 写入 Android 富文本剪贴板失败：{err}");
        false
    } else {
        true
    }
}

/// 另存结果：应记到编辑器上的本地路径，以及平台目标标识（Android SAF URI）。
pub(super) struct SavedTarget {
    pub(super) path: PathBuf,
    pub(super) uri: Option<String>,
}

/// 保存动作的去向判定结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveDestination<'a> {
    /// Android 已有 SAF 目标：原地写回该 URI（不弹系统另存框）。
    AndroidUri(&'a str),
    /// Android 私有目录副本（无源 URI）：弹另存框导出到用户位置。
    AndroidPrivateCopy,
    /// 普通本地已有路径：后台直接覆盖写盘。
    ExistingPath,
    /// 新建文档尚无路径：首次保存弹另存框选择位置。
    NewFilePrompt,
}

/// 判定保存去向（纯函数，便于覆盖 Android 分支的回归测试）。
///
/// 已有 `content://` 源 URI 的文档必须原地写回；只有无 URI 的私有副本与
/// 尚无路径的新文档才弹另存框。非 Android 平台忽略 URI 与私有路径概念。
fn plan_save_destination<'a>(
    file_path: Option<&Path>,
    document_uri: Option<&'a str>,
    android: bool,
    private_path: bool,
) -> SaveDestination<'a> {
    if file_path.is_none() {
        return SaveDestination::NewFilePrompt;
    }
    if android {
        if let Some(uri) = document_uri.filter(|uri| uri.starts_with("content://")) {
            return SaveDestination::AndroidUri(uri);
        }
        if private_path {
            return SaveDestination::AndroidPrivateCopy;
        }
    }
    SaveDestination::ExistingPath
}

/// 把字节写入另存目标并在需要时提交（Android SAF 导出到用户选择的位置）。
///
/// 普通平台按本地路径原子写盘；Android SAF 目标先写临时文件、留一份应用私有
/// 副本再 `commit()` 导出（提交成功后框架会删除临时文件）。返回应记到编辑器上的
/// 路径与 SAF URI（非 SAF 目标为 `None`）。
pub(super) fn write_to_save_path(
    save_path: SavePath,
    contents: &[u8],
    default_extension: &str,
) -> anyhow::Result<SavedTarget> {
    let needs_commit = save_path.needs_commit();
    let target_uri = save_path.target().map(str::to_owned);
    let mut path = save_path.path().to_path_buf();
    // 需要提交的目标由框架按建议文件名建好临时路径，改名会让 commit 找不到文件。
    if !needs_commit && path.extension().is_none() {
        path.set_extension(default_extension);
    }
    crate::atomic_file::write_bytes(&path, contents)
        .with_context(|| format!("failed to write '{}'", path.display()))?;
    if !needs_commit {
        return Ok(SavedTarget {
            path,
            uri: target_uri,
        });
    }
    // 提交前先留副本：commit 成功后会删除临时文件，副本用于保留标题、重启恢复
    // 与建议文件名；同时记下 SAF URI，下次保存直接写回该位置。
    #[cfg(target_os = "android")]
    let remembered = crate::android_paths::remember_saved_copy(
        &path,
        target_uri.as_deref(),
        save_path.display_name(),
    );
    save_path
        .commit()
        .with_context(|| format!("failed to export '{}'", path.display()))?;
    #[cfg(target_os = "android")]
    let path = remembered.unwrap_or(path);
    Ok(SavedTarget {
        path,
        uri: target_uri,
    })
}

/// 统计文本中指定标记的最长连续长度。
fn longest_marker_run(text: &str, marker: char) -> usize {
    let mut longest = 0usize;
    let mut current = 0usize;

    for ch in text.chars() {
        if ch == marker {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }

    longest
}

/// 选取不会与内容冲突的安全代码围栏（反引号或波浪线）。
pub(super) fn safe_code_fence(content: &str) -> String {
    let longest_backticks = longest_marker_run(content, '`');
    if longest_backticks < 3 {
        return "```".to_string();
    }

    let longest_tildes = longest_marker_run(content, '~');
    "~".repeat(longest_tildes.max(2) + 1)
}

/// 带语言信息时选取安全围栏：信息串含反引号则用波浪线。
pub(super) fn safe_code_fence_with_info(content: &str, info: Option<&str>) -> String {
    if info.is_some_and(|info| info.contains('`')) {
        let longest_tildes = longest_marker_run(content, '~');
        return "~".repeat(longest_tildes.max(2) + 1);
    }

    safe_code_fence(content)
}

/// 计算代码块序列化围栏：优先沿用解析时记录的原文围栏变体（`~~~`、更长的
/// 围栏串），保证保存往返不改写用户写法；变体对当前内容不再安全闭合
/// （内容中出现长度达到围栏的同类标记串，或反引号围栏配含反引号的信息串）
/// 时回退到按内容重算。
pub(super) fn code_fence_markdown(
    content: &str,
    info: Option<&str>,
    variant: Option<(char, usize)>,
) -> String {
    let computed = safe_code_fence_with_info(content, info);
    if let Some((ch, len)) = variant {
        let info_has_backtick = info.is_some_and(|info| info.contains('`'));
        let closes_safely =
            !(ch == '`' && info_has_backtick) && longest_marker_run(content, ch) < len;
        if closes_safely {
            return ch.to_string().repeat(len);
        }
    }
    computed
}

/// UTF-8 字节序标记：仅出现在文件开头时剥离。
const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// 非 UTF-8 文档错误：展示方据此换成「编码不支持」文案，而不是原始解码错误串。
#[derive(Debug)]
pub(crate) struct NonUtf8Document;

impl std::fmt::Display for NonUtf8Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("file is not valid UTF-8")
    }
}

impl std::error::Error for NonUtf8Document {}

/// 读取 Markdown 文档文件：剥掉开头 BOM，非 UTF-8 内容返回 [`NonUtf8Document`]。
///
/// 直接 `read_to_string` 会把 BOM 留在正文首块里显示成一个不可见字符；
/// 而非 UTF-8 文件只能拿到 `stream did not contain valid UTF-8` 这类系统串，
/// 用户看不出是编码问题，故此处用类型化错误让展示方能换成可读文案。
pub(crate) fn read_markdown_file(path: &Path) -> anyhow::Result<String> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read '{}'", path.display()))?;
    let bytes = bytes.strip_prefix(UTF8_BOM).unwrap_or(&bytes);
    String::from_utf8(bytes.to_vec()).map_err(|_| anyhow::anyhow!(NonUtf8Document))
}

/// 读取失败的用户可读文案：非 UTF-8 换成编码提示，其余沿用原始错误信息。
pub(crate) fn read_error_detail(err: &anyhow::Error, path: &Path, i18n: &I18nSnapshot) -> String {
    if err.downcast_ref::<NonUtf8Document>().is_some() {
        return i18n.t(
            "message_file_not_utf8",
            &[("path", &path.display().to_string())],
        );
    }
    err.to_string()
}

impl Editor {
    /// 按当前视图模式序列化文档文本。
    pub(super) fn serialized_document_text(&self, cx: &App) -> String {
        let derived = self.derived_document(cx);
        if self.view_mode == super::ViewMode::Source {
            derived.raw_source.to_string()
        } else {
            derived.markdown.to_string()
        }
    }

    /// 计算另存对话框的默认目录与建议文件名。
    pub(super) fn save_dialog_defaults(&self) -> (PathBuf, Option<String>) {
        if let Some(path) = self.file_path.as_ref() {
            let directory = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let suggested_name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string());
            (directory, suggested_name)
        } else {
            (
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                Some("untitled.md".to_string()),
            )
        }
    }

    /// 应用保存成功后的状态（路径、SAF 目标、脏标记、标题刷新与最近文件记录）。
    pub(super) fn apply_successful_save(
        &mut self,
        path: PathBuf,
        uri: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.document_uri = uri;
        self.file_path = Some(path);
        self.document_dirty = false;
        self.pending_window_edited = false;
        self.pending_window_title_refresh = true;
        self.pending_close_after_save = false;
        self.close_dialog_restore_focus = None;
        // 已落盘：作废未完成的草稿任务并删除残留草稿，避免误提示恢复。
        self.cancel_draft_save();
        self.clear_draft(cx);
        self.sync_workspace_after_document_path_change(cx);
        // 文档内容已变更：让双向链接悬停预览缓存失效，避免显示旧摘要。
        if let Some(cache) = cx.try_global::<crate::wiki_link::WikiLinkCache>() {
            cache.invalidate();
        }
        // 保存成功也写入最近文件：Android 重启后据此恢复上次编辑的文档。
        if let Some(path) = self.file_path.clone() {
            crate::app_menu::record_recent_file_from_editor(&path, cx);
            // Android 进程随时可能被系统回收：立即落盘最近文件，避免防抖窗口内丢失。
            #[cfg(target_os = "android")]
            crate::config::flush_recent_files();
        }
        cx.notify();
    }

    /// 在窗口弹出保存失败提示。
    pub(super) fn show_save_failed_prompt(
        window: &mut Window,
        detail: String,
        cx: &mut Context<Self>,
    ) {
        let i18n = cx.global::<I18nManager>().snapshot();
        let ok = i18n.t("dialog_ok", &[]);
        let title = i18n.t("message_save_failed", &[]);
        let buttons = [ok.as_str()];
        // 对话框 future 必须轮询才会弹出：转交后台任务等待用户响应。
        let prompt = window.prompt(PromptLevel::Critical, &title, Some(&detail), &buttons, cx);
        cx.spawn(async move |_, _| {
            let _ = prompt.await;
        })
        .detach();
    }

    /// 后台写盘完成后的统一收尾：清理进度、应用保存结果或提示失败。
    ///
    /// 写盘期间若又发生编辑，保留脏标记；此时即使有「保存后关闭」请求也先再存一次，
    /// 避免关闭时丢掉写盘期间的修改。
    fn finish_background_save(
        &mut self,
        window: &mut Window,
        saved_path: PathBuf,
        saved_uri: Option<String>,
        written_markdown: String,
        result: anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) {
        self.end_busy(BusyOperation::Saving, cx);
        match result {
            Ok(()) => {
                let close_after_save = self.pending_close_after_save;
                let replace_after_save = self.pending_drop_replace_after_save;
                let new_document_after_save = self.pending_new_document_after_save;
                let snapshot_path = saved_path.clone();
                let snapshot_text = written_markdown.clone();
                self.apply_successful_save(saved_path, saved_uri, cx);
                // 保存点版本快照：去重与清理在后台完成，不阻塞界面。
                // 开关与保留策略来自偏好设置。
                let retention = super::version_history::SnapshotRetention::from_preferences();
                if retention.enabled
                    && let Ok(dirs) = crate::config::RumarkConfigDirs::from_system()
                {
                    cx.background_executor()
                        .spawn(async move {
                            let _ = super::version_history::save_snapshot(
                                &dirs,
                                &snapshot_path,
                                &snapshot_text,
                                retention,
                            );
                        })
                        .detach();
                    // 快照在后台落盘，稍后失效侧栏缓存让新保存点及时出现。
                    let editor_weak = cx.entity().downgrade();
                    cx.spawn(async move |_, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(500))
                            .await;
                        if let Some(editor) = editor_weak.upgrade() {
                            editor.update(cx, |editor, cx| {
                                editor.invalidate_workspace_snapshots(cx);
                            });
                        }
                    })
                    .detach();
                }
                // 写盘期间若又发生编辑，保留脏标记，让下一次保存覆盖新内容。
                let changed_during_write = self.serialized_document_text(cx) != written_markdown;
                if changed_during_write {
                    self.document_dirty = true;
                    self.pending_window_edited = true;
                    self.schedule_draft_save(cx);
                }
                self.sync_window_edited_flag(window, false, cx);
                if new_document_after_save {
                    if changed_during_write {
                        // 写盘期间的修改还没落盘：排期再存一次，完成后再新建。
                        self.pending_save = true;
                    } else {
                        self.reset_to_blank_new_document(cx);
                        window.set_window_edited(false);
                    }
                } else if replace_after_save {
                    self.replace_after_successful_save(window, cx);
                } else if close_after_save {
                    if changed_during_write {
                        // 写盘期间的修改还没落盘：排期再存一次，完成后再关闭。
                        self.pending_save = true;
                    } else {
                        self.close_after_confirmation(window, cx);
                    }
                }
            }
            Err(err) => {
                if self.pending_close_after_save {
                    self.discard_pending_close_after_save(cx);
                }
                if self.pending_drop_replace_after_save {
                    self.abort_pending_drop_replace_after_save(cx);
                }
                if self.pending_new_document_after_save {
                    self.abort_pending_new_document_after_save(cx);
                }
                Self::show_save_failed_prompt(window, err.to_string(), cx);
            }
        }
    }

    /// 保存到已有路径：序列化在 UI 线程完成，写盘交给后台线程，完成后回主线程应用状态。
    pub(super) fn save_to_existing_path_async(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_saving() || self.save_prompt_pending {
            return;
        }
        // 不能用窗口句柄 downcast 到 Editor：多标签窗口根视图是 EditorTabs，子编辑器由弱引用找回。
        let window_handle = window.window_handle();
        let markdown = self.serialized_document_text(cx);
        let executor = cx.background_executor().clone();
        self.begin_busy(BusyOperation::Saving, cx);
        let save_path = path.clone();
        let written = markdown.clone();
        cx.spawn(async move |weak_self, cx| {
            let write_text = markdown.clone();
            let write_path = save_path.clone();
            let result = executor
                .spawn(async move {
                    crate::atomic_file::write_text(&write_path, &write_text)
                        .map_err(anyhow::Error::from)
                })
                .await;
            let _ = window_handle.update(cx, move |_root, window, app| {
                let _ = weak_self.update(app, move |this, cx| {
                    this.finish_background_save(window, save_path, None, written, result, cx);
                });
            });
        })
        .detach();
    }

    /// 保存到已记住的 Android SAF 目标：直接写回原 URI，不再弹系统另存对话框。
    ///
    /// 同时刷新应用私有副本，使标题、工作区与重启恢复始终拿到最新内容。
    #[cfg(target_os = "android")]
    pub(super) fn save_to_android_uri_async(
        &mut self,
        uri: String,
        cached_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_saving() || self.save_prompt_pending {
            return;
        }
        let Some(window_handle) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let markdown = self.serialized_document_text(cx);
        let executor = cx.background_executor().clone();
        self.begin_busy(BusyOperation::Saving, cx);
        let written = markdown.clone();
        let save_uri = uri.clone();
        cx.spawn(async move |_this, cx| {
            let write_text = markdown.clone();
            let cached = cached_path.clone();
            let target_uri = save_uri.clone();
            let result = executor
                .spawn(async move {
                    // 先更新应用私有副本（供标题与重启恢复），再写回 SAF 目标。
                    crate::atomic_file::write_text(&cached, &write_text).map_err(|err| {
                        anyhow::anyhow!("failed to write '{}': {err}", cached.display())
                    })?;
                    let uri_path = PathBuf::from(&target_uri);
                    let receiver = rgpui_android::document_picker::write_file(
                        &uri_path,
                        write_text.into_bytes(),
                    );
                    receiver
                        .await
                        .map_err(|err| anyhow::anyhow!("failed to write '{target_uri}': {err}"))?
                        .map_err(|err| anyhow::anyhow!("failed to write '{target_uri}': {err}"))
                })
                .await;
            let _ = window_handle.update(cx, move |this, window, cx| {
                this.finish_background_save(
                    window,
                    cached_path,
                    Some(save_uri),
                    written,
                    result,
                    cx,
                );
            });
        })
        .detach();
    }

    /// 同步保存到已有路径（仅性能基线测试使用）。
    #[cfg(test)]
    pub(super) fn save_to_existing_path(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let markdown = self.serialized_document_text(cx);
        match crate::atomic_file::write_text(path, &markdown) {
            Ok(_) => {
                self.apply_successful_save(path.to_path_buf(), None, cx);
                window.set_window_edited(false);
                true
            }
            Err(err) => {
                Self::show_save_failed_prompt(window, err.to_string(), cx);
                false
            }
        }
    }

    /// 弹框让用户选择路径后异步保存文档。
    ///
    /// 不在弹框前序列化：对话框期间文档可能继续被编辑，写盘前重新取当前
    /// 文本才能避免「保存旧内容却清掉脏标记」的静默丢数据。
    fn save_document_via_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving() || self.save_prompt_pending {
            return;
        }
        let (default_dir, suggested_name) = self.save_dialog_defaults();
        // 标记另存对话框挂起：期间再触发保存（快捷键/按钮）不再重复弹框。
        self.save_prompt_pending = true;
        let prompt = crate::path_prompt::editor_prompt_for_new_path(
            self,
            window,
            cx,
            &default_dir,
            suggested_name.as_deref(),
        );
        let weak_editor = cx.entity().downgrade();
        let weak_editor_for_cancel = weak_editor.clone();
        let weak_editor_for_error = weak_editor.clone();
        let weak_editor_for_write_error = weak_editor.clone();
        let window_handle = window.window_handle();
        let should_close_after_save = self.pending_close_after_save;
        let should_new_document_after_save = self.pending_new_document_after_save;

        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let save_path = match prompt.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => {
                    let _ = weak_editor_for_cancel.update(cx, |this, cx| {
                        this.save_prompt_pending = false;
                        if should_close_after_save {
                            this.discard_pending_close_after_save(cx);
                        }
                        if should_new_document_after_save {
                            this.abort_pending_new_document_after_save(cx);
                        }
                        cx.notify();
                    });
                    return;
                }
                Ok(Err(err)) => {
                    let _ = weak_editor_for_error.update(cx, |this, cx| {
                        this.save_prompt_pending = false;
                        if should_close_after_save {
                            this.discard_pending_close_after_save(cx);
                        }
                        if should_new_document_after_save {
                            this.abort_pending_new_document_after_save(cx);
                        }
                        cx.notify();
                    });
                    show_save_error(window_handle, err.to_string(), cx).await;
                    return;
                }
            };

            // 对话框结束后取「此刻」的文档，而不是弹框前的快照。
            let Ok(markdown) = weak_editor.update(cx, |this, cx| {
                this.begin_busy(BusyOperation::Saving, cx);
                this.serialized_document_text(cx)
            }) else {
                return;
            };

            let write_markdown = markdown.clone();
            let result = cx.background_executor().clone().spawn(async move {
                write_to_save_path(save_path, write_markdown.as_bytes(), "md")
            });
            let saved = match result.await {
                Ok(saved) => saved,
                Err(err) => {
                    let _ = weak_editor_for_write_error.update(cx, |this, cx| {
                        this.save_prompt_pending = false;
                        this.end_busy(BusyOperation::Saving, cx);
                        if should_close_after_save {
                            this.discard_pending_close_after_save(cx);
                        }
                        if should_new_document_after_save {
                            this.abort_pending_new_document_after_save(cx);
                        }
                        cx.notify();
                    });
                    show_save_error(window_handle, err.to_string(), cx).await;
                    return;
                }
            };

            let written = markdown.clone();
            let _ = window_handle.update(cx, move |_root, window, app| {
                let _ = weak_editor.update(app, move |this, cx| {
                    this.save_prompt_pending = false;
                    this.end_busy(BusyOperation::Saving, cx);
                    let new_document_after_save = this.pending_new_document_after_save;
                    this.apply_successful_save(saved.path, saved.uri, cx);
                    // 写盘期间若又发生编辑，保留脏标记，让下一次保存覆盖新内容。
                    let changed_during_write = this.serialized_document_text(cx) != written;
                    if changed_during_write {
                        this.document_dirty = true;
                        this.pending_window_edited = true;
                        this.schedule_draft_save(cx);
                    }
                    if new_document_after_save {
                        if changed_during_write {
                            // 写盘期间的修改还没落盘：排期再存一次，完成后再新建。
                            this.pending_save = true;
                        } else {
                            this.reset_to_blank_new_document(cx);
                        }
                    }
                    this.sync_window_edited_flag(window, false, cx);
                    if should_close_after_save {
                        this.close_after_confirmation(window, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 保存文档：有路径直接写，无路径走另存弹框。
    ///
    /// Android 上已有文档若恢复出原 SAF URI（系统文件选择器导入的源文档，或
    /// 另存成功时记录的目标），直接原地覆盖写回，不再弹系统另存对话框；
    /// 只有没有源 URI 的私有副本（旧缓存/无侧车数据）才退回另存弹框，
    /// 新建文档（无路径）首次保存仍走系统另存弹框选择位置。
    pub(crate) fn save_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.document_loading {
            return;
        }
        #[cfg(target_os = "android")]
        let private_path = self
            .file_path
            .as_deref()
            .is_some_and(crate::android_paths::is_private_path);
        #[cfg(not(target_os = "android"))]
        let private_path = false;
        match plan_save_destination(
            self.file_path.as_deref(),
            self.document_uri.as_deref(),
            cfg!(target_os = "android"),
            private_path,
        ) {
            SaveDestination::AndroidUri(uri) => {
                #[cfg(target_os = "android")]
                if let Some(path) = self.file_path.clone() {
                    self.save_to_android_uri_async(uri.to_string(), path, window, cx);
                }
                #[cfg(not(target_os = "android"))]
                {
                    let _ = uri;
                }
            }
            SaveDestination::AndroidPrivateCopy | SaveDestination::NewFilePrompt => {
                self.save_document_via_prompt(window, cx);
            }
            SaveDestination::ExistingPath => {
                if let Some(path) = self.file_path.clone() {
                    // 写盘在后台线程完成；成功后按 pending_close_after_save 关闭窗口。
                    self.save_to_existing_path_async(path, window, cx);
                }
            }
        }
    }

    /// 另存文档：始终弹框选择路径。
    pub(crate) fn save_document_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.document_loading {
            return;
        }
        self.save_document_via_prompt(window, cx);
    }

    /// 导出当前文档为单文件 HTML（含内嵌图片直显，无需网络）。
    ///
    /// 经 `pulldown-cmark`（GFM 全开）转正文，套极简样式外壳后经另存弹框落盘，
    /// 不引入浏览器/PDF 重型依赖。
    pub(crate) fn export_document_as_html(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let markdown = self.serialized_document_text(cx);
        let title = self
            .file_path
            .as_ref()
            .and_then(|path| path.file_stem())
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or("untitled")
            .to_string();
        let toc_title = cx
            .global::<I18nManager>()
            .snapshot()
            .t("export_toc_title", &[]);
        let (include_toc, dark) = export_html_options(cx);
        let base_dir = self.image_paste_root_dir().ok();
        let (default_dir, _) = self.save_dialog_defaults();
        let suggested_name = format!("{title}.html");
        let prompt = crate::path_prompt::editor_prompt_for_new_path(
            self,
            window,
            cx,
            &default_dir,
            Some(&suggested_name),
        );
        let window_handle = window.window_handle();
        let executor = cx.background_executor().clone();
        let editor = cx.entity().downgrade();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let save_path = match prompt.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(err)) => {
                    show_export_error(window_handle, err.to_string(), cx).await;
                    return;
                }
            };
            let _ = editor.update(cx, |this, cx| this.begin_busy(BusyOperation::Exporting, cx));
            let result = executor
                .spawn(async move {
                    // HTML 生成与写盘都在后台完成：长文档/大图不再卡住界面。
                    let html = markdown_to_standalone_html(
                        &markdown,
                        &title,
                        dark,
                        include_toc,
                        &toc_title,
                        base_dir.as_deref(),
                    );
                    write_to_save_path(save_path, html.as_bytes(), "html")
                })
                .await;
            let _ = editor.update(cx, |this, cx| this.end_busy(BusyOperation::Exporting, cx));
            if let Err(err) = result {
                show_export_error(window_handle, err.to_string(), cx).await;
            }
        })
        .detach();
    }

    /// 复制当前文档的单文件 HTML 到剪贴板（与文件导出同模板，免落盘快发博客/邮件）。
    #[allow(dead_code)]
    pub(crate) fn copy_html_to_clipboard(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let markdown = self.serialized_document_text(cx);
        let title = self
            .file_path
            .as_ref()
            .and_then(|path| path.file_stem())
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or("untitled")
            .to_string();
        let toc_title = cx
            .global::<I18nManager>()
            .snapshot()
            .t("export_toc_title", &[]);
        let (include_toc, dark) = export_html_options(cx);
        let base_dir = self.image_paste_root_dir().ok();
        let executor = cx.background_executor().clone();
        let editor = cx.entity().downgrade();
        self.begin_busy(BusyOperation::Exporting, cx);
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let html = executor
                .spawn(async move {
                    markdown_to_standalone_html(
                        &markdown,
                        &title,
                        dark,
                        include_toc,
                        &toc_title,
                        base_dir.as_deref(),
                    )
                })
                .await;
            let _ = editor.update(cx, move |this, cx| {
                this.end_busy(BusyOperation::Exporting, cx);
                cx.write_to_clipboard(ClipboardItem::new_string(html));
            });
        })
        .detach();
    }

    /// 把当前文档排版成目标平台的富文本写入剪贴板。
    ///
    /// 同时写 `text/html` 与纯文本降级：公众号 / 知乎等编辑器取 HTML 分支，
    /// 不支持富文本的目标拿到原始 Markdown。样式在渲染时内联，不依赖样式表。
    pub(crate) fn copy_rich_html_to_clipboard(
        &mut self,
        platform: crate::export::rich_text::RichPlatform,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 今日头条手机端只消费纯文本粘贴，不读取 text/html：静默写富文本剪贴板
        // 会让用户误以为排版成功，因此先明确提示并给出网页版入口 / 纯文本降级。
        #[cfg(target_os = "android")]
        if platform == crate::export::rich_text::RichPlatform::Toutiao {
            self.prompt_toutiao_mobile_unsupported(window, cx);
            return;
        }
        let markdown = self.serialized_document_text(cx);
        let base_dir = self.image_paste_root_dir().ok();
        // 不静默压缩图片，也不无条件弹窗：只有预估复制后总大小达到告警值
        // （RICH_COPY_WARN_BYTES）且有图片时才询问是否压缩；未达到直接原样复制。
        use crate::export::rich_text::{RICH_COPY_WARN_BYTES, estimate_rich_copy, format_size};
        let estimate = estimate_rich_copy(&markdown, base_dir.as_deref());
        if estimate.total_bytes > RICH_COPY_WARN_BYTES && estimate.image_count > 0 {
            let i18n = cx.global::<I18nManager>().snapshot();
            let title = i18n.t("copy_rich_compress_prompt_title", &[]);
            let size = format_size(estimate.total_bytes);
            let detail = i18n.t("copy_rich_compress_prompt_detail", &[("size", &size)]);
            let compress = i18n.t("copy_rich_compress_action", &[]);
            let original = i18n.t("copy_rich_original_action", &[]);
            let cancel = i18n.t("dialog_cancel", &[]);
            let buttons = [compress.as_str(), original.as_str(), cancel.as_str()];
            let prompt = window.prompt(PromptLevel::Info, &title, Some(&detail), &buttons, cx);
            cx.notify();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let Ok(choice) = prompt.await else {
                    return;
                };
                if choice > 1 {
                    return;
                }
                let _ = this.update(cx, |editor, cx| {
                    editor.start_rich_copy(platform, markdown, base_dir, choice == 0, cx);
                });
            })
            .detach();
            return;
        }
        self.start_rich_copy(platform, markdown, base_dir, false, cx);
    }

    /// 在后台线程渲染富文本并写入剪贴板。
    ///
    /// `compress_images` 由复制前的用户确认决定；提示与告警只做反馈，不再隐式改图。
    fn start_rich_copy(
        &mut self,
        platform: crate::export::rich_text::RichPlatform,
        markdown: String,
        base_dir: Option<PathBuf>,
        compress_images: bool,
        cx: &mut Context<Self>,
    ) {
        // 纯文本降级副本：原 markdown 要移进后台任务，剪贴板回填时还要用一次。
        let plain_text = markdown.clone();
        let executor = cx.background_executor().clone();
        let editor = cx.entity().downgrade();
        self.begin_busy(BusyOperation::Exporting, cx);
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let output = executor
                .spawn(async move {
                    crate::export::rich_text::render_rich_html_report(
                        &markdown,
                        platform,
                        base_dir.as_deref(),
                        compress_images,
                    )
                })
                .await;
            let _ = editor.update(cx, move |this, cx| {
                this.end_busy(BusyOperation::Exporting, cx);
                let stats = output.stats;
                let warning = stats.total_bytes > crate::export::rich_text::RICH_COPY_WARN_BYTES
                    || stats.oversized_images > 0;
                let notice = Editor::copy_rich_notice_text(
                    &cx.global::<I18nManager>().snapshot(),
                    &stats,
                    warning,
                );
                #[cfg(target_os = "android")]
                if write_android_html_clipboard(&output.html, &plain_text) {
                    this.show_transient_notice(notice, warning, cx);
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_html(output.html, Some(plain_text)));
                this.show_transient_notice(notice, warning, cx);
            });
        })
        .detach();
    }

    /// 拼接复制排版的体积反馈文案：总量、图片占比、压缩效果与过大告警。
    pub(crate) fn copy_rich_notice_text(
        i18n: &I18nSnapshot,
        stats: &crate::export::rich_text::RichHtmlStats,
        warning: bool,
    ) -> String {
        use crate::export::rich_text::format_size;

        let total = format_size(stats.total_bytes);
        let mut parts = vec![i18n.t("copy_rich_done", &[("size", &total)])];
        if stats.image_count > 0 {
            let image_size = format_size(stats.image_bytes);
            let count = stats.image_count.to_string();
            parts.push(i18n.t(
                "copy_rich_images",
                &[("count", &count), ("size", &image_size)],
            ));
        }
        if stats.optimized_images > 0 {
            let count = stats.optimized_images.to_string();
            let before = format_size(stats.original_image_bytes);
            let after = format_size(stats.image_bytes);
            parts.push(i18n.t(
                "copy_rich_optimized",
                &[("count", &count), ("before", &before), ("after", &after)],
            ));
        }
        if stats.oversized_images > 0 {
            let count = stats.oversized_images.to_string();
            parts.push(i18n.t("copy_rich_oversized_images", &[("count", &count)]));
        }
        if warning {
            parts.push(i18n.t("copy_rich_too_large", &[]));
        }
        parts.join("；")
    }

    /// 今日头条手机端粘贴只接受纯文本：提示改用网页版或复制纯文本 Markdown。
    #[cfg(target_os = "android")]
    fn prompt_toutiao_mobile_unsupported(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        const TOUTIAO_WEB_URL: &str = "https://mp.toutiao.com/";
        let i18n = cx.global::<I18nManager>().snapshot();
        let title = i18n.t("toutiao_mobile_title", &[]);
        let detail = i18n.t("toutiao_mobile_detail", &[]);
        let open_web = i18n.t("toutiao_mobile_open_web", &[]);
        let copy_plain = i18n.t("toutiao_mobile_copy_plain", &[]);
        let cancel = i18n.t("dialog_cancel", &[]);
        let buttons = [open_web.as_str(), copy_plain.as_str(), cancel.as_str()];
        let prompt = window.prompt(PromptLevel::Info, &title, Some(&detail), &buttons, cx);
        // 菜单动作经 with_active_editor 的异步任务分发：Android 上异步设置 prompt
        // 可能不主动出帧，补一次 notify 触发重绘，避免提示框要再点一下才出现。
        cx.notify();
        let window_handle = window.window_handle();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(choice) = prompt.await else {
                return;
            };
            match choice {
                0 => {
                    let _ = cx.update_window(window_handle, |_view: AnyView, _window, cx| {
                        cx.open_url(TOUTIAO_WEB_URL);
                    });
                }
                1 => {
                    let _ = this.update(cx, |editor, cx| {
                        let markdown = editor.serialized_document_text(cx);
                        cx.write_to_clipboard(ClipboardItem::new_string(markdown));
                    });
                }
                _ => {}
            }
        })
        .detach();
    }

    /// 复制当前文档的 Markdown 全文到剪贴板（渲染/源码模式各自按序列化文本复制）。
    #[allow(dead_code)]
    pub(crate) fn copy_markdown_to_clipboard(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let markdown = self.serialized_document_text(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(markdown));
    }

    /// 按格式导出文档（PDF/DOCX）：另存弹框选定路径后，排版渲染在后台线程完成再落盘。
    ///
    /// 渲染失败（如中文 PDF 缺中文字体）弹窗说明；渲染不再占用 UI 线程，
    /// 长文档导出期间窗口仍可交互。
    #[cfg(any(
        feature = "export-pdf",
        feature = "export-docx",
        feature = "export-epub"
    ))]
    pub(crate) fn export_document_with_format(
        &mut self,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let markdown = self.serialized_document_text(cx);
        let title = self
            .file_path
            .as_ref()
            .and_then(|path| path.file_stem())
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or("untitled")
            .to_string();
        let (include_toc, _) = export_html_options(cx);
        let options = crate::export::ExportOptions {
            title: title.clone(),
            include_toc,
            base_dir: self.image_paste_root_dir().ok(),
        };
        // 缺字体的提示文案要在主线程取好：后台任务只产出字节或错误，不碰 i18n 全局。
        let cjk_font_hint = cx
            .global::<I18nManager>()
            .snapshot()
            .t("message_export_missing_cjk_font", &[]);
        let (default_dir, _) = self.save_dialog_defaults();
        let suggested_name = format!("{title}.{}", format.extension());
        let prompt = crate::path_prompt::editor_prompt_for_new_path(
            self,
            window,
            cx,
            &default_dir,
            Some(&suggested_name),
        );
        let window_handle = window.window_handle();
        let extension = format.extension();
        let executor = cx.background_executor().clone();
        let editor = cx.entity().downgrade();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let save_path = match prompt.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(err)) => {
                    show_export_error(window_handle, err.to_string(), cx).await;
                    return;
                }
            };
            let _ = editor.update(cx, |this, cx| this.begin_busy(BusyOperation::Exporting, cx));
            // 渲染丢给后台执行器：这段排版在 UI 线程上会让窗口卡住。
            let rendered = executor
                .spawn(async move { render_export_bytes(format, &markdown, &options) })
                .await;
            let bytes = match rendered {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ =
                        editor.update(cx, |this, cx| this.end_busy(BusyOperation::Exporting, cx));
                    let detail = export_error_detail(format, &err, &cjk_font_hint);
                    show_export_error(window_handle, detail, cx).await;
                    return;
                }
            };
            // 写盘同样放后台：大文件原子写含 fsync，不应占住 UI 线程。
            let written = executor
                .spawn(async move { write_to_save_path(save_path, &bytes, extension) })
                .await;
            let _ = editor.update(cx, |this, cx| this.end_busy(BusyOperation::Exporting, cx));
            if let Err(err) = written {
                show_export_error(window_handle, err.to_string(), cx).await;
            }
        })
        .detach();
    }

    /// 发布到博客 / 静态站点目录：写出带 Front Matter 的 Markdown。
    ///
    /// 未配置目录时先弹出目录选择框，选中的目录会写回偏好供下次直接使用。
    #[allow(dead_code)]
    pub(crate) fn publish_to_blog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let markdown = self.serialized_document_text(cx);
        let title = self
            .file_path
            .as_ref()
            .and_then(|path| path.file_stem())
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or("untitled")
            .to_string();
        let configured = crate::config::read_app_preferences()
            .map(|preferences| preferences.publish_dir)
            .unwrap_or_default();
        let configured = configured.trim();
        if !configured.is_empty() {
            self.finish_publish(markdown, title, PathBuf::from(configured), window, cx);
            return;
        }

        // 首次发布：询问目标目录，选中后记住并立即发布。
        let prompt_title = cx
            .global::<I18nManager>()
            .t("dialog_publish_blog_prompt", &[]);
        let prompt = crate::path_prompt::editor_prompt_for_paths(
            self,
            window,
            cx,
            PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(prompt_title.into()),
            },
        );
        let window_handle = window.window_handle();
        cx.spawn(
            async move |weak_self: WeakEntity<Self>, cx: &mut AsyncApp| {
                let Ok(Ok(Some(paths))) = prompt.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                let dir = PathBuf::from(path);
                let _ = crate::config::set_publish_dir(&dir.to_string_lossy());
                let _ = window_handle.update(cx, move |_root, window, app| {
                    let _ = weak_self.update(app, move |editor, cx| {
                        editor.finish_publish(markdown, title, dir, window, cx);
                    });
                });
            },
        )
        .detach();
    }

    /// 执行发布并提示结果（成功给出落盘路径，失败给出错误详情）。
    fn finish_publish(
        &mut self,
        markdown: String,
        title: String,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let i18n = cx.global::<I18nManager>().snapshot();
        let ok = i18n.t("dialog_ok", &[]);
        let (title_text, detail, level) =
            match crate::publish::publish_markdown(&markdown, &title, &dir) {
                Ok(path) => (
                    i18n.t("message_publish_succeeded", &[]),
                    path.display().to_string(),
                    PromptLevel::Info,
                ),
                Err(err) => (
                    i18n.t("message_publish_failed", &[]),
                    err.to_string(),
                    PromptLevel::Critical,
                ),
            };
        let buttons = [ok.as_str()];
        let prompt = window.prompt(level, &title_text, Some(&detail), &buttons, cx);
        cx.spawn(async move |_, _| {
            let _ = prompt.await;
        })
        .detach();
    }
}

/// 后台渲染错误的用户可读文案：仅 PDF 会因缺中文字体失败，
/// 提示文案由主线程预先取好后传入（后台线程不碰 i18n 全局）。
#[cfg(feature = "export-pdf")]
fn export_error_detail(format: ExportFormat, err: &anyhow::Error, cjk_font_hint: &str) -> String {
    if matches!(format, ExportFormat::Pdf) && crate::export::pdf::is_missing_cjk_font(err) {
        return cjk_font_hint.to_string();
    }
    err.to_string()
}

/// 无 PDF 功能时只有普通错误文案。
#[cfg(all(
    not(feature = "export-pdf"),
    any(feature = "export-docx", feature = "export-epub")
))]
fn export_error_detail(_format: ExportFormat, err: &anyhow::Error, _cjk_font_hint: &str) -> String {
    err.to_string()
}

/// 在后台线程渲染导出字节（纯函数，不触碰任何 UI 上下文）。
#[cfg(any(
    feature = "export-pdf",
    feature = "export-docx",
    feature = "export-epub"
))]
fn render_export_bytes(
    format: ExportFormat,
    markdown: &str,
    options: &crate::export::ExportOptions,
) -> anyhow::Result<Vec<u8>> {
    match format {
        #[cfg(feature = "export-pdf")]
        ExportFormat::Pdf => crate::export::pdf::render_pdf_bytes(markdown, options),
        #[cfg(feature = "export-docx")]
        ExportFormat::Docx => crate::export::docx::render_docx_bytes(markdown, options),
        #[cfg(feature = "export-epub")]
        ExportFormat::Epub => crate::export::epub::render_epub_bytes(markdown, options),
    }
}

/// 导出目录条目：源码行号、标题级别、展示文本与锚点。
struct ExportHeading {
    line: usize,
    level: u8,
    label: String,
    slug: String,
}

/// 标题转锚点：保留字母数字（含中文）与 `-`/`_`，空白转 `-`，其余丢弃；空时回退 `section`。
fn slugify_heading(label: &str) -> String {
    let mut slug = String::new();
    for ch in label.trim().chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
        } else if ch.is_whitespace() {
            slug.push('-');
        }
    }
    // 合并连续 `-` 并去首尾。
    let mut compact = String::with_capacity(slug.len());
    let mut last_dash = true;
    for ch in slug.chars() {
        if ch == '-' {
            if !last_dash {
                compact.push(ch);
            }
            last_dash = true;
        } else {
            compact.push(ch);
            last_dash = false;
        }
    }
    let compact = compact.trim_matches('-').to_string();
    if compact.is_empty() {
        "section".to_string()
    } else {
        compact
    }
}

/// 去掉行内 Markdown 标记，取目录展示文本（代码/强调/链接取其文本）。
fn strip_inline_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '`' => {}
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '!' if chars.peek() == Some(&'[') => {
                chars.next();
                // 图片整体丢弃（替代文本不进目录）。
                let _ = take_bracketed(&mut chars);
                skip_parenthesized(&mut chars);
            }
            '[' => {
                let label = take_bracketed(&mut chars);
                // 链接 `[文本](目标)` 只保留文本。
                skip_parenthesized(&mut chars);
                out.push_str(&label);
            }
            '*' | '_' | '~' => {}
            _ => out.push(ch),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 跳过紧随其后的 `(...)` 目标（调用方保证尚未消费 `(`）。
fn skip_parenthesized(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    if chars.peek() != Some(&'(') {
        return;
    }
    chars.next();
    let mut depth = 1;
    for next in chars.by_ref() {
        if next == '(' {
            depth += 1;
        } else if next == ')' {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
    }
}

/// 取方括号内文本（调用方保证已消费 `[`）。
fn take_bracketed(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut label = String::new();
    let mut depth = 1;
    for ch in chars.by_ref() {
        if ch == '[' {
            depth += 1;
            label.push(ch);
        } else if ch == ']' {
            depth -= 1;
            if depth == 0 {
                break;
            }
            label.push(ch);
        } else {
            label.push(ch);
        }
    }
    label
}

/// 收集 Markdown 中的 ATX 标题（跳过围栏代码块），锚点按序去重。
fn collect_export_headings(markdown: &str) -> Vec<ExportHeading> {
    use std::collections::HashMap;

    let mut headings = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut used: HashMap<String, usize> = HashMap::new();
    for (line_idx, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some((marker, len)) = fence {
            let run = trimmed.chars().take_while(|&c| c == marker).count();
            if run >= len && trimmed[marker.len_utf8() * run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if let Some(opening) = crate::components::BlockKind::parse_fence_opening(trimmed.trim_end())
        {
            fence = Some((opening.ch, opening.len));
            continue;
        }
        let Some((level, title)) = crate::components::BlockKind::parse_heading_line(line) else {
            continue;
        };
        let label = strip_inline_markdown(&title);
        let base = slugify_heading(&label);
        let count = used.entry(base.clone()).or_insert(0);
        let slug = if *count == 0 {
            base
        } else {
            format!("{base}-{}", *count)
        };
        *count += 1;
        headings.push(ExportHeading {
            line: line_idx,
            level,
            label,
            slug,
        });
    }
    headings
}

/// 给标题行注入 `{#锚点}`（已有显式属性的行跳过），返回带锚点的新源码。
fn inject_heading_ids(markdown: &str, headings: &[ExportHeading]) -> String {
    if headings.is_empty() {
        return markdown.to_string();
    }
    let by_line: std::collections::HashMap<usize, &ExportHeading> = headings
        .iter()
        .map(|heading| (heading.line, heading))
        .collect();
    markdown
        .lines()
        .enumerate()
        .map(|(idx, line)| {
            let Some(heading) = by_line.get(&idx) else {
                return line.to_string();
            };
            if line.contains("{#") {
                return line.to_string();
            }
            format!("{} {{#{}}}", line.trim_end(), heading.slug)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 渲染嵌套目录导航（无标题时返回空）。
fn render_export_toc(headings: &[ExportHeading], toc_title: &str) -> String {
    if headings.is_empty() {
        return String::new();
    }
    let mut toc = String::from("<nav class=\"toc\">\n<strong>");
    toc.push_str(&html_escape(toc_title));
    toc.push_str("</strong>\n");
    // 嵌套 `<ul>` 必须放进父 `<li>` 内才符合 HTML 规范：让每个 `<li>` 延迟闭合，
    // 降层时先关 `<li>` 再关 `<ul>`，避免 `<ul>` 直接挂在 `<ul>` 下的非法结构
    //（旧实现连续 push `<ul>`，浏览器虽容错但语义错乱）。跳级标题压平到下一层，
    // 防止中间层级缺位时出现空嵌套。
    let mut open_depth = 0usize;
    for heading in headings {
        let raw_level = heading.level.clamp(1, 6) as usize;
        let level = if open_depth == 0 {
            1
        } else {
            raw_level.min(open_depth + 1)
        };
        if level > open_depth {
            for _ in 0..(level - open_depth) {
                toc.push_str("<ul>\n");
            }
            open_depth = level;
        } else if level == open_depth {
            toc.push_str("</li>\n");
        } else {
            toc.push_str("</li>\n");
            for _ in 0..(open_depth - level) {
                toc.push_str("</ul>\n");
                toc.push_str("</li>\n");
            }
            open_depth = level;
        }
        toc.push_str("<li><a href=\"#");
        toc.push_str(&html_escape(&heading.slug));
        toc.push_str("\">");
        toc.push_str(&html_escape(&heading.label));
        toc.push_str("</a>\n");
    }
    for _ in 0..open_depth {
        toc.push_str("</li>\n");
        toc.push_str("</ul>\n");
    }
    toc.push_str("</nav>\n");
    toc
}

/// 读取 HTML 导出选项（目录开关 + 配色），偏好缺失时回退默认值。
fn export_html_options(cx: &App) -> (bool, bool) {
    use crate::config::ExportThemeMode;

    let (include_toc, theme) = crate::config::read_app_preferences()
        .map(|preferences| (preferences.export_include_toc, preferences.export_theme))
        .unwrap_or((true, ExportThemeMode::FollowEditor));
    let dark = match theme {
        ExportThemeMode::Light => false,
        ExportThemeMode::Dark => true,
        ExportThemeMode::FollowEditor => {
            crate::theme::theme_mode_for_id(&crate::theme::active_theme_id(cx))
                == rgpui::ThemeMode::Dark
        }
    };
    (include_toc, dark)
}

/// 把 Markdown 转为单文件 HTML（GFM 表格/删除线/任务列表/脚注全开，明暗跟随编辑器主题）。
///
/// 有标题且 `include_toc` 为真时在正文前插入嵌套目录（标题行注入 `{#锚点}` 供跳转）。
/// 本地图片按 `base_dir` 解析后内嵌为 `data:` URI，导出文件脱离文档目录也能直显；
/// 远程图片保留原地址（单文件不承诺离线显示网络图）。
fn markdown_to_standalone_html(
    markdown: &str,
    title: &str,
    dark: bool,
    include_toc: bool,
    toc_title: &str,
    base_dir: Option<&Path>,
) -> String {
    use pulldown_cmark::{Options, Parser, html};
    // 单文件 HTML 导出同样只输出正文：Front Matter 留给 Markdown 源文件本身。
    let markdown = crate::front_matter::strip(markdown);
    let headings = collect_export_headings(markdown);
    // 目录关闭时不注入锚点，保持正文干净。
    let anchored = if include_toc {
        inject_heading_ids(markdown, &headings)
    } else {
        markdown.to_string()
    };
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_HEADING_ATTRIBUTES);
    let parser = Parser::new_ext(&anchored, options);
    let mut body = String::new();
    html::push_html(
        &mut body,
        sanitize_export_events(
            render_mermaid_events(embed_local_image_events(parser, base_dir)).into_iter(),
        ),
    );
    let toc = if include_toc {
        render_export_toc(&headings, toc_title)
    } else {
        String::new()
    };
    let escaped_title = html_escape(title);
    // 明暗两套极简样式：浅色沿用 GitHub 浅灰，暗色用编辑器暗底 + 浅字，对比度优先可读。
    let (page_bg, text, pre_bg, border, quote_fg, link) = if dark {
        (
            "#0d1117", "#e6edf3", "#161b22", "#30363d", "#8b949e", "#79c0ff",
        )
    } else {
        (
            "#ffffff", "#24292f", "#f6f8fa", "#d0d7de", "#57606a", "#0969da",
        )
    };
    format!(
        "<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n\
        <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
        <meta name=\"color-scheme\" content=\"{}\">\n\
        <title>{escaped_title}</title>\n<style>\n\
        body{{max-width:860px;margin:2rem auto;padding:0 1.25rem;line-height:1.7;background:{page_bg};\
        font-family:system-ui,-apple-system,\"Segoe UI\",Roboto,\"Noto Sans\",\
        \"PingFang SC\",\"Microsoft YaHei\",sans-serif;color:{text};}}\n\
        a{{color:{link};}}\n\
        pre{{background:{pre_bg};padding:1rem;overflow:auto;border-radius:6px;}}\n\
        code{{font-family:ui-monospace,Consolas,monospace;}}\n\
        table{{border-collapse:collapse;width:100%;}}\n\
        th,td{{border:1px solid {border};padding:6px 12px;text-align:left;}}\n\
        img{{max-width:100%;}}\nblockquote{{border-left:4px solid {border};\
        margin:0;padding:0 1rem;color:{quote_fg};}}\n.toc{{background:{pre_bg};\
        border:1px solid {border};border-radius:6px;padding:.5rem 1rem;margin-bottom:1.5rem;}}\n\
        .toc ul{{margin:.25rem 0;padding-left:1.2em;}}\n.toc a{{text-decoration:none;}}\n\
        </style>\n</head>\n\
        <body>\n{toc}{body}\n</body>\n</html>\n",
        if dark { "dark" } else { "light" },
    )
}

/// 把事件流中的本地图片目标替换为内嵌 `data:` URI（读取失败保留原地址）。
fn embed_local_image_events<'a>(
    events: impl Iterator<Item = pulldown_cmark::Event<'a>>,
    base_dir: Option<&Path>,
) -> impl Iterator<Item = pulldown_cmark::Event<'a>> {
    events.map(move |event| match event {
        pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let embedded =
                crate::export::image::load_local_image_bytes(&dest_url, base_dir).map(|bytes| {
                    let path = crate::export::image::resolve_local_path(&dest_url, base_dir);
                    let mime = Editor::embedded_mime_for_extension(&path);
                    Editor::embedded_data_uri(mime, &bytes)
                });
            let dest_url = match embedded {
                Some(uri) => pulldown_cmark::CowStr::from(uri),
                None => dest_url,
            };
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            })
        }
        other => other,
    })
}

/// 把事件流中的 Mermaid 围栏块替换为内嵌 SVG 图片（渲染失败保留源码）。
///
/// 编辑器内 Mermaid 是富渲染块，单文件 HTML 不应把它退化成等宽源码。
/// 生成的 `<img src="data:image/svg+xml;base64,...">` 会经后续安全清洗，
/// svg data URL 在 `<img>` 上下文已被白名单放行。
fn render_mermaid_events<'a>(
    events: impl Iterator<Item = pulldown_cmark::Event<'a>>,
) -> Vec<pulldown_cmark::Event<'a>> {
    use pulldown_cmark::{CodeBlockKind, CowStr, Event, Tag, TagEnd};

    let events: Vec<_> = events.collect();
    let mut out = Vec::with_capacity(events.len());
    let mut index = 0;
    while index < events.len() {
        let is_mermaid = match &events[index] {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                crate::components::mermaid::is_mermaid_info_string(Some(info))
            }
            _ => false,
        };
        if !is_mermaid {
            out.push(events[index].clone());
            index += 1;
            continue;
        }

        // 收集围栏内的源码，连同闭合事件一起替换为一张图片。
        let mut source = String::new();
        let mut end = index + 1;
        while end < events.len() && !matches!(events[end], Event::End(TagEnd::CodeBlock)) {
            match &events[end] {
                Event::Text(text) => source.push_str(text),
                Event::SoftBreak | Event::HardBreak => source.push('\n'),
                _ => {}
            }
            end += 1;
        }
        let has_closing_fence = end < events.len();
        if has_closing_fence {
            end += 1;
        }

        if let Some(svg) = crate::export::mermaid::render_svg(&source) {
            let uri = crate::export::mermaid::svg_data_uri(&svg);
            out.push(Event::Html(CowStr::Boxed(
                format!("<img src=\"{uri}\" alt=\"Mermaid\">").into_boxed_str(),
            )));
        } else {
            out.extend(events[index..end].iter().cloned());
        }
        index = end;
    }
    out
}

/// 把 Markdown 事件流里的原始 HTML 片段替换为清洗后的安全标记。
///
/// `pulldown-cmark` 默认把原始 HTML 原样写出，导出的 HTML 与剪贴板内容
/// 因此会带上可执行脚本。清洗按标签逐个进行，块级与行内片段同样适用。
fn sanitize_export_events<'a>(
    events: impl Iterator<Item = pulldown_cmark::Event<'a>>,
) -> impl Iterator<Item = pulldown_cmark::Event<'a>> {
    events.map(|event| match event {
        pulldown_cmark::Event::Html(raw) | pulldown_cmark::Event::InlineHtml(raw) => {
            pulldown_cmark::Event::Html(pulldown_cmark::CowStr::from(
                crate::components::markdown::html::sanitize_html_fragment(&raw),
            ))
        }
        other => other,
    })
}

/// 转义 HTML 标题中的特殊字符。
fn html_escape(text: &str) -> String {
    crate::components::markdown::html::escape_html_text(text)
}

/// 在保存窗口上显示失败提示（异步任务用）。
pub(super) async fn show_save_error(
    window_handle: AnyWindowHandle,
    detail: String,
    cx: &mut AsyncApp,
) {
    let _ = cx.update_window(
        window_handle,
        move |_view: AnyView, window: &mut Window, cx: &mut App| {
            let i18n = cx.global::<I18nManager>().snapshot();
            let ok = i18n.t("dialog_ok", &[]);
            let title = i18n.t("message_save_failed", &[]);
            let buttons = [ok.as_str()];
            let prompt = window.prompt(PromptLevel::Critical, &title, Some(&detail), &buttons, cx);
            cx.spawn(async move |_| {
                let _ = prompt.await;
            })
            .detach();
        },
    );
}

/// 在导出窗口上显示失败提示。
async fn show_export_error(window_handle: AnyWindowHandle, detail: String, cx: &mut AsyncApp) {
    let _ = cx.update_window(
        window_handle,
        move |_view: AnyView, window: &mut Window, cx: &mut App| {
            let i18n = cx.global::<I18nManager>().snapshot();
            let ok = i18n.t("dialog_ok", &[]);
            let title = i18n.t("message_export_failed", &[]);
            let buttons = [ok.as_str()];
            let prompt = window.prompt(PromptLevel::Critical, &title, Some(&detail), &buttons, cx);
            cx.spawn(async move |_| {
                let _ = prompt.await;
            })
            .detach();
        },
    );
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        NonUtf8Document, SaveDestination, code_fence_markdown, collect_export_headings,
        html_escape, markdown_to_standalone_html, plan_save_destination, read_error_detail,
        read_markdown_file, safe_code_fence, safe_code_fence_with_info, slugify_heading,
        strip_inline_markdown,
    };

    /// 已有 Android 文档恢复出源 SAF URI 时必须原地写回，不能弹另存框。
    #[test]
    fn android_existing_document_with_source_uri_saves_in_place() {
        let path = Path::new("/data/user/0/app/files/rgpui-import-1/doc.md");
        let plan = plan_save_destination(
            Some(path),
            Some("content://com.android.providers.downloads.documents/document/42"),
            true,
            true,
        );
        assert_eq!(
            plan,
            SaveDestination::AndroidUri(
                "content://com.android.providers.downloads.documents/document/42"
            )
        );
    }

    /// 只有无源 URI 的私有副本才退回另存对话框；新建文档首次保存也弹框。
    #[test]
    fn android_private_copy_without_uri_and_new_document_prompt() {
        let private_path = Path::new("/data/user/0/app/files/rgpui-import-old/doc.md");
        assert_eq!(
            plan_save_destination(Some(private_path), None, true, true),
            SaveDestination::AndroidPrivateCopy
        );
        // 非 content:// 的脏数据不算有效 SAF 目标。
        assert_eq!(
            plan_save_destination(Some(private_path), Some("file:///tmp/doc.md"), true, true),
            SaveDestination::AndroidPrivateCopy
        );
        assert_eq!(
            plan_save_destination(None, None, true, false),
            SaveDestination::NewFilePrompt
        );
    }

    /// 普通本地已有路径直接后台覆盖写盘。
    #[test]
    fn desktop_existing_path_saves_without_prompt() {
        let path = Path::new("/home/user/notes.md");
        assert_eq!(
            plan_save_destination(Some(path), None, false, false),
            SaveDestination::ExistingPath
        );
    }

    #[test]
    fn safe_code_fence_is_longer_than_any_inner_backtick_run() {
        assert_eq!(safe_code_fence("plain code"), "```");
        assert_eq!(safe_code_fence("```\ncode"), "~~~");
        assert_eq!(safe_code_fence("value = `````"), "~~~");
        assert_eq!(safe_code_fence("```\n~~~"), "~~~~");
    }

    #[test]
    fn safe_code_fence_with_info_uses_tildes_when_info_contains_backticks() {
        assert_eq!(
            safe_code_fence_with_info("plain code", Some("we`rd")),
            "~~~"
        );
        assert_eq!(
            safe_code_fence_with_info("plain\n~~~\ncode", Some("we`rd")),
            "~~~~"
        );
        assert_eq!(safe_code_fence_with_info("plain code", Some("rust")), "```");
    }

    #[test]
    fn code_fence_markdown_reuses_variant_when_safe() {
        // 无冲突：原样保留原文变体。
        assert_eq!(code_fence_markdown("a\nb", None, Some(('~', 3))), "~~~");
        assert_eq!(code_fence_markdown("a\nb", None, Some(('`', 4))), "````");
        assert_eq!(
            code_fence_markdown("a\nb", Some("rust"), Some(('~', 3))),
            "~~~"
        );
        // 原文波浪线而内容含 ``` 行：重算切到波浪线，字符匹配且长度足够，
        // 原样保留（内容中波浪线串长度 0 < 3，闭合安全）。
        assert_eq!(
            code_fence_markdown("```\nx\n```", None, Some(('~', 3))),
            "~~~"
        );
        // 原文反引号而内容含 ``` 行：重算换字符，回退到重算结果。
        assert_eq!(
            code_fence_markdown("```\nx\n```", None, Some(('`', 3))),
            "~~~"
        );
        // 原文波浪线而内容含波浪线围栏行：重算换回反引号（可安全闭合），回退。
        assert_eq!(
            code_fence_markdown("plain\n~~~~\ncode", None, Some(('~', 3))),
            "```"
        );
        // 无变体（交互创建）：按内容重算。
        assert_eq!(code_fence_markdown("plain code", None, None), "```");
    }

    #[test]
    fn standalone_html_keeps_gfm_table_and_escapes_title() {
        let html = markdown_to_standalone_html(
            "| a |\n| --- |\n| 1 |",
            "A&B <T>",
            false,
            true,
            "目录",
            None,
        );
        assert!(html.contains("<table>"), "html: {html:?}");
        assert!(
            html.contains("<title>A&amp;B &lt;T&gt;</title>"),
            "html: {html:?}"
        );
        assert!(html.contains("meta charset"), "html: {html:?}");
        assert!(html.contains("color-scheme"), "html: {html:?}");
        // 无标题时不生成目录。
        assert!(!html.contains("<nav class=\"toc\">"), "html: {html:?}");
    }

    #[test]
    fn standalone_html_skips_front_matter() {
        let html = markdown_to_standalone_html(
            "---\ntitle: 元数据\n---\n\n# 正文\n",
            "T",
            false,
            false,
            "目录",
            None,
        );
        assert!(html.contains("<h1>正文</h1>"), "html: {html}");
        assert!(!html.contains("元数据"), "html: {html}");
    }

    #[test]
    fn standalone_html_renders_mermaid_as_image() {
        let html = markdown_to_standalone_html(
            "# T\n\n```mermaid\nflowchart TD\n  A --> B\n```\n",
            "T",
            false,
            false,
            "目录",
            None,
        );
        assert!(
            html.contains("<img src=\"data:image/svg+xml;base64,"),
            "html: {html}"
        );
        assert!(!html.contains("language-mermaid"), "html: {html}");
    }

    #[test]
    fn standalone_html_mermaid_failure_keeps_source() {
        let html = markdown_to_standalone_html(
            "```mermaid\n这不是图表\n```\n",
            "T",
            false,
            false,
            "目录",
            None,
        );
        assert!(html.contains("这不是图表"), "html: {html}");
    }

    #[test]
    fn standalone_html_dark_mode_uses_dark_palette() {
        let light = markdown_to_standalone_html("# T", "T", false, true, "目录", None);
        let dark = markdown_to_standalone_html("# T", "T", true, true, "目录", None);
        assert!(light.contains("#ffffff"), "html: {light:?}");
        assert!(dark.contains("#0d1117"), "html: {dark:?}");
        assert!(
            dark.contains("color-scheme\" content=\"dark\""),
            "html: {dark:?}"
        );
    }

    #[test]
    fn standalone_html_toc_can_be_disabled() {
        let html = markdown_to_standalone_html("# A\n\ntext", "T", false, false, "目录", None);
        assert!(!html.contains("<nav class=\"toc\">"), "html: {html:?}");
        assert!(!html.contains("{#a}"), "html: {html:?}");
        assert!(html.contains("<h1>A</h1>"), "html: {html:?}");
    }

    #[test]
    fn export_toc_collects_headings_skips_fences_and_dedupes_slugs() {
        let markdown = "# 快速开始\n\n```md\n# 忽略\n```\n\n## 快速开始\n\n### 安装指南\n";
        let headings = collect_export_headings(markdown);
        assert_eq!(headings.len(), 3);
        assert_eq!(headings[0].slug, "快速开始");
        assert_eq!(headings[1].slug, "快速开始-1");
        assert_eq!(headings[2].slug, "安装指南");
        assert_eq!(headings[2].level, 3);
    }

    #[test]
    fn export_toc_renders_nested_nav_with_anchors() {
        let markdown = "# A\n\n## B\n\n# A\n";
        let html = markdown_to_standalone_html(markdown, "T", false, true, "Contents", None);
        assert!(html.contains("<nav class=\"toc\">"), "html: {html:?}");
        assert!(html.contains("<strong>Contents</strong>"), "html: {html:?}");
        assert!(html.contains("href=\"#a\""), "html: {html:?}");
        assert!(html.contains("href=\"#a-1\""), "html: {html:?}");
        assert!(html.contains("id=\"a\""), "html: {html:?}");
    }

    #[test]
    fn export_toc_nests_ul_inside_li() {
        // 嵌套 <ul> 必须落在 <li> 内：不得出现 `<ul>` 直接跟 `<ul>` 的非法结构。
        let markdown = "# A\n\n## B\n\n### C\n\n## D\n\n# E\n";
        let html = markdown_to_standalone_html(markdown, "T", false, true, "目录", None);
        assert!(!html.contains("<ul>\n<ul>"), "存在裸露的嵌套 ul：{html:?}");
        // 每个子 ul 前应有未闭合的 <li>（以 `</a>\n<ul>` 形式出现）。
        assert!(html.contains("</a>\n<ul>"), "子列表未嵌进 li：{html:?}");
    }

    #[test]
    fn slugify_and_strip_cover_cjk_and_links() {
        assert_eq!(slugify_heading("快速 开始！"), "快速-开始");
        assert_eq!(slugify_heading("  "), "section");
        assert_eq!(
            strip_inline_markdown("**加粗**与[链接](https://x.com)"),
            "加粗与链接"
        );
        assert_eq!(strip_inline_markdown("`代码` ![图](./x.png)"), "代码");
    }

    #[test]
    fn html_escape_covers_special_characters() {
        assert_eq!(html_escape("A&B<>\"'"), "A&amp;B&lt;&gt;&quot;&#39;");
    }

    #[test]
    fn standalone_html_escapes_script_blocks() {
        let html = markdown_to_standalone_html(
            "<script>alert(1)</script>\n\n正文",
            "T",
            false,
            false,
            "目录",
            None,
        );
        assert!(!html.contains("<script>"), "html: {html:?}");
        assert!(html.contains("&lt;script&gt;"), "html: {html:?}");
        assert!(html.contains("正文"), "html: {html:?}");
    }

    #[test]
    fn standalone_html_drops_event_handlers_and_javascript_urls() {
        let html = markdown_to_standalone_html(
            "<img src=\"a.png\" onerror=\"alert(1)\">\n\n<a href=\"javascript:alert(1)\">x</a>",
            "T",
            false,
            false,
            "目录",
            None,
        );
        assert!(!html.contains("onerror"), "html: {html:?}");
        assert!(!html.contains("javascript:"), "html: {html:?}");
        assert!(html.contains("<img src=\"a.png\">"), "html: {html:?}");
    }

    #[test]
    fn standalone_html_keeps_safe_html_blocks() {
        let html = markdown_to_standalone_html(
            "<details open>\n<summary>标题</summary>\n正文\n</details>",
            "T",
            false,
            false,
            "目录",
            None,
        );
        assert!(html.contains("<details open=\"\">"), "html: {html:?}");
        assert!(html.contains("<summary>标题</summary>"), "html: {html:?}");
        assert!(html.contains("</details>"), "html: {html:?}");
    }

    #[test]
    fn standalone_html_embeds_local_images_as_data_uri() {
        let root = std::env::temp_dir().join(format!("rumark-html-img-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("assets")).expect("temp dir");
        std::fs::write(root.join("assets/pic.png"), b"fake-png-bytes").expect("write image");

        let markdown = "![图](./assets/pic.png)\n\n![远程](https://example.com/a.png)\n\n![缺图](./missing.png)";
        let html = markdown_to_standalone_html(markdown, "T", false, false, "目录", Some(&root));
        assert!(html.contains("data:image/png;base64,"), "html: {html:?}");
        assert!(!html.contains("./assets/pic.png"), "html: {html:?}");
        // 远程地址保留原样，缺失文件不内嵌也不报错。
        assert!(html.contains("https://example.com/a.png"), "html: {html:?}");
        assert!(html.contains("./missing.png"), "html: {html:?}");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn read_markdown_file_strips_leading_bom_and_keeps_inner_one() {
        let root = std::env::temp_dir().join(format!("rumark-read-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");

        let bom_path = root.join("bom.md");
        std::fs::write(
            &bom_path,
            [&[0xEF, 0xBB, 0xBF][..], "# 标题".as_bytes()].concat(),
        )
        .expect("write bom file");
        assert_eq!(read_markdown_file(&bom_path).unwrap(), "# 标题");

        // 正文中间的 BOM 不是文件开头标记，原样保留。
        let inner_path = root.join("inner.md");
        std::fs::write(&inner_path, "a\u{FEFF}b").expect("write inner file");
        assert_eq!(read_markdown_file(&inner_path).unwrap(), "a\u{FEFF}b");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn read_error_detail_separates_encoding_from_io_failures() {
        let root = std::env::temp_dir().join(format!("rumark-read-err-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");

        let gbk_path = root.join("gbk.md");
        std::fs::write(&gbk_path, [0xC4, 0xE3, 0xBA, 0xC3]).expect("write gbk file");
        let encoding_err = read_markdown_file(&gbk_path).expect_err("non UTF-8 should fail");
        assert!(encoding_err.downcast_ref::<NonUtf8Document>().is_some());

        let missing_path = root.join("missing.md");
        let io_err = read_markdown_file(&missing_path).expect_err("missing file should fail");
        assert!(io_err.downcast_ref::<NonUtf8Document>().is_none());

        let zh = crate::i18n::I18nManager::new_with_language_id("zh-CN").snapshot();
        let detail = read_error_detail(&encoding_err, &gbk_path, &zh);
        assert!(detail.contains("UTF-8"), "zh encoding detail: {detail}");
        assert!(detail.contains(&gbk_path.display().to_string()));
        // 非编码类错误沿用原始信息，不套编码文案。
        let detail = read_error_detail(&io_err, &missing_path, &zh);
        assert!(detail.contains("failed to read"), "zh io detail: {detail}");
        assert!(!detail.contains("UTF-8"), "zh io detail: {detail}");

        let en = crate::i18n::I18nManager::new_with_language_id("en-US").snapshot();
        let detail = read_error_detail(&encoding_err, &gbk_path, &en);
        assert!(detail.contains("UTF-8"), "en encoding detail: {detail}");

        let _ = std::fs::remove_dir_all(root);
    }
}
