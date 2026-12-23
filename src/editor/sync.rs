//! WebDAV 同步动作：上传 / 下载当前文档，内容冲突时先确认。
//!
//! 网络请求在后台线程执行，结果回到窗口线程弹提示；下载替换文档会标记为
//! 未保存，避免静默覆盖用户的本地修改。

use rgpui::*;

use super::Editor;
use crate::i18n::I18nManager;
use crate::webdav::WebDavConfig;

impl Editor {
    /// 当前文档对应的远端文件名（未关联文件的文档返回 `None`）。
    fn sync_file_name(&self) -> Option<String> {
        self.file_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string())
    }

    /// 上传当前文档到 WebDAV（远端内容不同时先确认覆盖）。
    pub(crate) fn sync_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = WebDavConfig::from_preferences();
        let Some(name) = self.sync_file_name() else {
            return;
        };
        if !config.is_configured() {
            show_notice(window, "message_sync_not_configured", String::new(), cx);
            return;
        }
        let text = self.serialized_document_text(cx);
        let any_handle = window.window_handle();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |_this, cx| {
            let remote = executor
                .spawn({
                    let config = config.clone();
                    let name = name.clone();
                    async move { crate::webdav::download(&config, &name) }
                })
                .await;
            let remote = match remote {
                Ok(remote) => remote,
                Err(err) => {
                    show_notice_in_window(any_handle, "message_sync_failed", err.to_string(), cx)
                        .await;
                    return;
                }
            };
            // 远端已有不同内容：覆盖前确认。
            if remote.as_deref().is_some_and(|remote| remote != text) {
                let choice = confirm_in_window(
                    any_handle,
                    "message_sync_overwrite_title",
                    "message_sync_overwrite_detail",
                    cx,
                )
                .await;
                if choice != 0 {
                    return;
                }
            }
            let result = executor
                .spawn({
                    let config = config.clone();
                    let name = name.clone();
                    let text = text.clone();
                    async move { crate::webdav::upload(&config, &name, &text) }
                })
                .await;
            match result {
                Ok(()) => {
                    show_notice_in_window(any_handle, "message_sync_uploaded", String::new(), cx)
                        .await
                }
                Err(err) => {
                    show_notice_in_window(any_handle, "message_sync_failed", err.to_string(), cx)
                        .await
                }
            }
        })
        .detach();
    }

    /// 从 WebDAV 下载远端版本并替换当前文档（先确认，结果标记为未保存）。
    pub(crate) fn sync_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = WebDavConfig::from_preferences();
        let Some(name) = self.sync_file_name() else {
            return;
        };
        if !config.is_configured() {
            show_notice(window, "message_sync_not_configured", String::new(), cx);
            return;
        }
        let any_handle = window.window_handle();
        let Some(window_handle) = any_handle.downcast::<Editor>() else {
            return;
        };
        let executor = cx.background_executor().clone();
        cx.spawn(async move |_this, cx| {
            let remote = executor
                .spawn({
                    let config = config.clone();
                    let name = name.clone();
                    async move { crate::webdav::download(&config, &name) }
                })
                .await;
            let remote = match remote {
                Ok(remote) => remote,
                Err(err) => {
                    show_notice_in_window(any_handle, "message_sync_failed", err.to_string(), cx)
                        .await;
                    return;
                }
            };
            let Some(remote) = remote else {
                show_notice_in_window(any_handle, "message_sync_remote_missing", String::new(), cx)
                    .await;
                return;
            };
            let choice = confirm_in_window(
                any_handle,
                "message_sync_replace_title",
                "message_sync_replace_detail",
                cx,
            )
            .await;
            if choice != 0 {
                return;
            }
            let _ = window_handle.update(cx, |editor, _window, cx| {
                editor.replace_document_from_markdown(remote, None, cx);
                editor.mark_dirty(cx);
            });
        })
        .detach();
    }
}

/// 保存成功后把文档上传回它来自的 WebDAV 远端路径（失败弹窗提示）。
pub(super) fn upload_after_save(remote: String, text: String, cx: &mut Context<Editor>) {
    let config = WebDavConfig::from_preferences();
    if !config.is_configured() {
        return;
    }
    let window_handle = cx.active_window();
    let executor = cx.background_executor().clone();
    cx.spawn(async move |_this, cx| {
        let result = executor
            .spawn(async move { crate::webdav::upload(&config, &remote, &text) })
            .await;
        if let Err(err) = result
            && let Some(window) = window_handle
        {
            show_notice_in_window(window, "message_sync_failed", err.to_string(), cx).await;
        }
    })
    .detach();
}

/// 在窗口上显示一条单按钮提示。
fn show_notice(
    window: &mut Window,
    title_key: &'static str,
    detail: String,
    cx: &mut Context<Editor>,
) {
    let i18n = cx.global::<I18nManager>().snapshot();
    let title = i18n.t(title_key, &[]);
    let ok = i18n.t("dialog_ok", &[]);
    let buttons = [ok.as_str()];
    let detail = (!detail.is_empty()).then_some(detail.as_str());
    let prompt = window.prompt(PromptLevel::Info, &title, detail, &buttons, cx);
    cx.spawn(async move |_, _| {
        let _ = prompt.await;
    })
    .detach();
}

/// 在指定窗口上显示单按钮提示（异步上下文用）。
async fn show_notice_in_window(
    window_handle: AnyWindowHandle,
    title_key: &'static str,
    detail: String,
    cx: &mut AsyncApp,
) {
    let _ = cx.update_window(
        window_handle,
        move |_view: AnyView, window: &mut Window, cx: &mut App| {
            let i18n = cx.global::<I18nManager>().snapshot();
            let title = i18n.t(title_key, &[]);
            let ok = i18n.t("dialog_ok", &[]);
            let buttons = [ok.as_str()];
            let detail = (!detail.is_empty()).then_some(detail.as_str());
            let prompt = window.prompt(PromptLevel::Info, &title, detail, &buttons, cx);
            cx.spawn(async move |_| {
                let _ = prompt.await;
            })
            .detach();
        },
    );
}

/// 弹出确认框并等待选择（0 = 确认，其余 = 取消）。
async fn confirm_in_window(
    window_handle: AnyWindowHandle,
    title_key: &'static str,
    detail_key: &'static str,
    cx: &mut AsyncApp,
) -> usize {
    let prompt = cx.update_window(
        window_handle,
        move |_view: AnyView, window: &mut Window, cx: &mut App| {
            let i18n = cx.global::<I18nManager>().snapshot();
            let title = i18n.t(title_key, &[]);
            let detail = i18n.t(detail_key, &[]);
            let ok = i18n.t("dialog_ok", &[]);
            let cancel = i18n.t("pref_cancel", &[]);
            let buttons = [ok.as_str(), cancel.as_str()];
            window.prompt(PromptLevel::Warning, &title, Some(&detail), &buttons, cx)
        },
    );
    match prompt {
        Ok(prompt) => prompt.await.unwrap_or(1),
        Err(_) => 1,
    }
}
