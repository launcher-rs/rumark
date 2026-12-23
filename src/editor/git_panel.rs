//! Git 集成（轻量版）：当前文档的仓库状态、与 HEAD 的差异、提交与推送。
//!
//! 直接调用系统 `git` 命令（凭据由 Git 自己处理，不引入 libgit2）：
//! 初始状态在后台线程读取，「提交 / 推送」也放后台，结果回主线程刷新面板。
//! 差异复用版本历史的 LCS 算法，与「版本快照」窗口保持同一种呈现。

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use rgpui::input_ui::{Input, InputState};
use rgpui::prelude::FluentBuilder as _;
use rgpui::title_bar::TitleBar;
use rgpui::*;

use super::Editor;
use super::version_history::{DiffLine, DiffLineKind, line_diff};
use crate::i18n::I18nManager;
use crate::theme::{ThemeDimensions, ThemeTypography};

/// Git 面板打开时的仓库快照。
#[derive(Default)]
struct GitSnapshot {
    repo_root: Option<PathBuf>,
    branch: String,
    /// `git status --porcelain` 的状态码（空串为干净）。
    status: String,
    diff: Vec<DiffLine>,
    error: Option<String>,
}

/// 仓库概览（工作区侧栏用）：根目录、分支与当前文件状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitRepoStatus {
    pub(crate) repo_root: PathBuf,
    pub(crate) branch: String,
    pub(crate) status: String,
}

/// 读取当前文档的仓库概览；不在仓库内返回 `None`。
pub(crate) fn load_repo_status(file_path: &Path) -> Option<GitRepoStatus> {
    let dir = file_path.parent()?;
    let repo_root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).ok()?.trim());
    let branch = git(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|branch| branch.trim().to_string())
        .unwrap_or_default();
    let relative = file_path
        .strip_prefix(&repo_root)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file_path.to_string_lossy().replace('\\', "/"));
    let status = git(
        &repo_root,
        &["status", "--porcelain", "--", relative.as_str()],
    )
    .unwrap_or_default();
    Some(GitRepoStatus {
        repo_root,
        branch,
        status,
    })
}

/// 推送当前分支：没有上游时自动 `push -u origin <branch>`。
pub(crate) fn push_branch(repo_root: &Path, branch: &str) -> Result<()> {
    let has_upstream = git(repo_root, &["rev-parse", "--abbrev-ref", "@{u}"]).is_ok();
    if has_upstream || branch.is_empty() {
        git(repo_root, &["push"]).map(|_| ())
    } else {
        git(repo_root, &["push", "-u", "origin", branch]).map(|_| ())
    }
}

/// 运行 git 命令并返回标准输出；失败时带上 stderr。
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // 不等待终端输入：凭据缺失时直接失败，而不是挂起后台线程。
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("failed to run git {}", args.join(" ")))?;
    if !output.status.success() {
        anyhow::bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// 把 `git status --porcelain` 输出映射为简短状态码（取首行前两位）。
pub(crate) fn status_code(porcelain: &str) -> String {
    porcelain
        .lines()
        .next()
        .map(|line| line.chars().take(2).collect::<String>().trim().to_string())
        .unwrap_or_default()
}

/// 本地用户可读的状态说明键：空串为干净，`?` 为未跟踪，其余为已修改。
pub(crate) fn status_kind(porcelain: &str) -> &'static str {
    let code = status_code(porcelain);
    if code.is_empty() {
        "clean"
    } else if code.contains('?') {
        "untracked"
    } else {
        "modified"
    }
}

/// 读取仓库快照：仓库根、分支、文件状态与相对 HEAD 的差异。
fn load_snapshot(file_path: &Path) -> GitSnapshot {
    let Some(dir) = file_path.parent() else {
        return GitSnapshot {
            error: Some("document has no parent directory".to_string()),
            ..GitSnapshot::default()
        };
    };
    let repo_root = match git(dir, &["rev-parse", "--show-toplevel"]) {
        Ok(root) => PathBuf::from(root.trim()),
        Err(err) => {
            return GitSnapshot {
                error: Some(err.to_string()),
                ..GitSnapshot::default()
            };
        }
    };
    let branch = git(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|branch| branch.trim().to_string())
        .unwrap_or_default();
    let relative = file_path
        .strip_prefix(&repo_root)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file_path.to_string_lossy().replace('\\', "/"));
    let status = git(
        &repo_root,
        &["status", "--porcelain", "--", relative.as_str()],
    )
    .unwrap_or_default();
    // HEAD 里可能还没有这个文件（新建 / 未跟踪）：按空内容对比，整篇显示为新增。
    let head = git(&repo_root, &["show", &format!("HEAD:{relative}")]).unwrap_or_default();
    let current = std::fs::read_to_string(file_path).unwrap_or_default();
    GitSnapshot {
        repo_root: Some(repo_root),
        branch,
        status,
        diff: line_diff(&head, &current),
        error: None,
    }
}

/// Git 面板窗口：状态、差异、提交信息与推送。
pub(crate) struct GitPanelWindow {
    file_path: PathBuf,
    snapshot: GitSnapshot,
    commit_message: Entity<InputState>,
    busy: bool,
    /// 最近一次操作的结果：(是否成功, 文案)。
    message: Option<(bool, String)>,
    focus_handle: FocusHandle,
}

impl GitPanelWindow {
    fn new(file_path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = cx.global::<I18nManager>().t("git_commit_placeholder", &[]);
        let commit_message =
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.as_str()));
        let mut panel = Self {
            file_path,
            snapshot: GitSnapshot::default(),
            commit_message,
            busy: true,
            message: None,
            focus_handle: cx.focus_handle(),
        };
        panel.reload(cx);
        panel
    }

    /// 后台重新读取仓库快照并刷新面板。
    fn reload(&mut self, cx: &mut Context<Self>) {
        let file_path = self.file_path.clone();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_executor()
                .spawn(async move { load_snapshot(&file_path) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.snapshot = snapshot;
                panel.busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// 暂存当前文件并以输入框内容提交（后台执行）。
    fn commit(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.snapshot.repo_root.clone() else {
            return;
        };
        let message = self.commit_message.read(cx).value().to_string();
        if message.trim().is_empty() {
            let required = cx.global::<I18nManager>().t("git_commit_required", &[]);
            self.message = Some((false, required));
            cx.notify();
            return;
        }
        let committed = cx.global::<I18nManager>().t("git_committed", &[]);
        let Some(relative) = self.relative_path(&repo_root) else {
            return;
        };
        self.busy = true;
        self.message = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    git(&repo_root, &["add", "--", relative.as_str()])?;
                    git(
                        &repo_root,
                        &["commit", "-m", message.trim(), "--", relative.as_str()],
                    )
                    .map(|_| ())
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
                panel.message = Some(match result {
                    Ok(()) => (true, committed.clone()),
                    Err(err) => (false, err.to_string()),
                });
                cx.notify();
            });
            let _ = this.update(cx, |panel, cx| panel.reload(cx));
        })
        .detach();
    }

    /// 推送到远端（后台执行，凭据缺失时返回 git 的错误信息）。
    ///
    /// 分支还没有上游时自动 `push -u origin <branch>`，避免首次推送直接失败。
    fn push(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.snapshot.repo_root.clone() else {
            return;
        };
        let branch = self.snapshot.branch.clone();
        self.busy = true;
        self.message = None;
        let pushed = cx.global::<I18nManager>().t("git_pushed", &[]);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { push_branch(&repo_root, &branch) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = false;
                panel.message = Some(match result {
                    Ok(()) => (true, pushed.clone()),
                    Err(err) => (false, err.to_string()),
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// 当前文件相对仓库根的路径（`/` 分隔）。
    fn relative_path(&self, repo_root: &Path) -> Option<String> {
        self.file_path
            .strip_prefix(repo_root)
            .ok()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
    }
}

impl Render for GitPanelWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx).clone();
        let i18n = cx.global::<I18nManager>().snapshot();
        let t = &ThemeTypography::DEFAULT;
        let d = &ThemeDimensions::DEFAULT;
        let window_title = format!(
            "{} - {}",
            i18n.t("win_app_name", &[]),
            i18n.t("git_title", &[])
        );
        window.set_window_title(&window_title);

        let file_name = self
            .file_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let status_kind = status_kind(&self.snapshot.status);
        let status_label = match status_kind {
            "clean" => i18n.t("git_status_clean", &[]),
            "untracked" => i18n.t("git_status_untracked", &[]),
            _ => i18n.t("git_status_modified", &[]),
        };
        let status_color = match status_kind {
            "clean" => theme.success,
            "untracked" => theme.muted_foreground,
            _ => theme.warning,
        };

        let diff_rows: Vec<AnyElement> = self
            .snapshot
            .diff
            .iter()
            .map(|line| {
                let (prefix, color, background) = match line.kind {
                    DiffLineKind::Same => (" ", theme.foreground, None),
                    DiffLineKind::Added => ("+", theme.success, Some(theme.success.opacity(0.12))),
                    DiffLineKind::Removed => ("-", theme.danger, Some(theme.danger.opacity(0.12))),
                };
                let mut row = div()
                    .w_full()
                    .px(px(6.0))
                    .text_size(px(12.0))
                    .font_family("Consolas")
                    .text_color(color)
                    .child(SharedString::from(format!("{prefix}{}", line.text)));
                if let Some(background) = background {
                    row = row.bg(background);
                }
                row.into_any_element()
            })
            .collect();

        let can_act = self.snapshot.repo_root.is_some() && !self.busy;
        // 没有改动时提交必然失败，直接禁用更清楚。
        let can_commit = can_act && status_kind != "clean";
        let content = div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .key_context("GitPanel")
            .track_focus(&self.focus_handle)
            .bg(theme.background)
            .text_color(theme.foreground)
            .p(px(d.dialog_padding))
            .gap(px(d.dialog_gap))
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(t.dialog_body_size))
                            .font_weight(rgpui::FontWeight::SEMIBOLD)
                            .child(SharedString::from(file_name)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(
                                        if self.snapshot.branch.is_empty() {
                                            String::new()
                                        } else {
                                            format!("⎇ {}", self.snapshot.branch)
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(status_color)
                                    .child(SharedString::from(status_label)),
                            ),
                    ),
            )
            .when_some(self.snapshot.repo_root.clone(), |this, root| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(root.display().to_string())),
                )
            })
            .when_some(self.snapshot.error.clone(), |this, error| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .text_color(theme.danger)
                        .child(SharedString::from(error)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_scrollbar()
                    .flex()
                    .flex_col()
                    .children(diff_rows),
            )
            .when_some(self.message.clone(), |this, (ok, message)| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .text_color(if ok { theme.success } else { theme.danger })
                        .child(SharedString::from(message)),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(Input::new(&self.commit_message)),
                    )
                    .child(
                        Button::new("git-commit")
                            .label(i18n.t("git_commit", &[]))
                            .primary()
                            .disabled(!can_commit)
                            .on_click(cx.listener(|this, _, _, cx| this.commit(cx))),
                    )
                    .child(
                        Button::new("git-push")
                            .label(i18n.t("git_push", &[]))
                            .secondary()
                            .disabled(!can_act)
                            .on_click(cx.listener(|this, _, _, cx| this.push(cx))),
                    )
                    .child(
                        Button::new("git-refresh")
                            .label(i18n.t("git_refresh", &[]))
                            .secondary()
                            .disabled(!can_act)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .child(
                        Button::new("git-close")
                            .label(i18n.t("git_close", &[]))
                            .secondary()
                            .on_click(cx.listener(|_, _, window, _| window.remove_window())),
                    ),
            );

        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(
                TitleBar::new().child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(d.titlebar_brand_text_size))
                        .line_height(relative(1.0))
                        .font_weight(rgpui::FontWeight::SEMIBOLD)
                        .text_color(theme.button_secondary_foreground)
                        .child(SharedString::from(window_title)),
                ),
            )
            .child(content)
    }
}

impl Editor {
    /// 打开当前文档的 Git 面板（需要已保存到磁盘）。
    pub(crate) fn open_git_panel(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.file_path.clone() else {
            return;
        };
        let bounds = Bounds::centered(None, size(px(820.0), px(560.0)), cx);
        let handle = cx.open_window(
            crate::app_menu::rumark_window_options(bounds),
            move |window, cx| cx.new(|cx| GitPanelWindow::new(path, window, cx)),
        );
        if let Ok(handle) = handle {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DiffLineKind, git, load_snapshot, status_code, status_kind};

    #[test]
    fn snapshot_reports_untracked_then_clean_after_commit() {
        // 依赖系统 git：没有安装时跳过（功能本身就是调用 git）。
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let root = std::env::temp_dir().join(format!("rumark-git-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("temp dir");
        git(&root, &["init", "-q"]).expect("git init");
        git(&root, &["config", "user.email", "test@example.com"]).expect("config email");
        git(&root, &["config", "user.name", "Test"]).expect("config name");
        let file = root.join("note.md");
        std::fs::write(&file, "# 标题\n").expect("write note");

        let snapshot = load_snapshot(&file);
        assert!(snapshot.error.is_none(), "error: {:?}", snapshot.error);
        assert_eq!(snapshot.repo_root.as_deref(), Some(root.as_path()));
        assert_eq!(status_kind(&snapshot.status), "untracked");

        git(&root, &["add", "--", "note.md"]).expect("git add");
        git(&root, &["commit", "-qm", "init"]).expect("git commit");
        let snapshot = load_snapshot(&file);
        assert_eq!(status_kind(&snapshot.status), "clean");
        assert!(
            snapshot
                .diff
                .iter()
                .all(|line| line.kind == DiffLineKind::Same),
            "diff: {:?}",
            snapshot.diff
        );

        std::fs::write(&file, "# 标题\n\n新增\n").expect("edit note");
        let snapshot = load_snapshot(&file);
        assert_eq!(status_kind(&snapshot.status), "modified");
        assert!(
            snapshot
                .diff
                .iter()
                .any(|line| line.kind == DiffLineKind::Added)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn porcelain_status_maps_to_kind() {
        assert_eq!(status_kind(""), "clean");
        assert_eq!(status_kind("?? new.md\n"), "untracked");
        assert_eq!(status_kind(" M src/main.rs\n"), "modified");
        assert_eq!(status_kind("A  staged.md\n"), "modified");
        assert_eq!(status_code(" M src/main.rs\n"), "M");
        assert_eq!(status_code("?? new.md\n"), "??");
        assert_eq!(status_code(""), "");
    }
}
