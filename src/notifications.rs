//! 应用级诊断消息记录与只读历史窗口。

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rgpui::prelude::FluentBuilder as _;
use rgpui::*;
use serde::{Deserialize, Serialize};

use crate::app_menu::rumark_window_options;
use crate::i18n::I18nManager;
use crate::theme::ThemeDimensions;

const MAX_ENTRIES: usize = 1000;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    timestamp: String,
    level: Level,
    message: String,
}

#[derive(Default)]
struct HistoryStore {
    entries: VecDeque<Entry>,
    loaded: bool,
}

fn history_store() -> &'static Mutex<HistoryStore> {
    static HISTORY: OnceLock<Mutex<HistoryStore>> = OnceLock::new();
    HISTORY.get_or_init(|| Mutex::new(HistoryStore::default()))
}

fn load_history(store: &mut HistoryStore) {
    if store.loaded {
        return;
    }
    store.loaded = true;
    let Ok(dirs) = crate::config::RumarkConfigDirs::from_system() else {
        return;
    };
    let Ok(contents) = std::fs::read_to_string(dirs.notifications_file()) else {
        return;
    };
    if let Ok(entries) = serde_json::from_str::<VecDeque<Entry>>(&contents) {
        let skip = entries.len().saturating_sub(MAX_ENTRIES);
        store.entries = entries.into_iter().skip(skip).collect();
    }
}

fn persist_history(store: &HistoryStore) {
    let Ok(dirs) = crate::config::RumarkConfigDirs::from_system() else {
        return;
    };
    let Ok(contents) = serde_json::to_string(&store.entries) else {
        return;
    };
    let _ = crate::atomic_file::write_text(&dirs.notifications_file(), &contents);
}

/// 记录带时间戳的应用诊断消息，并保留有限数量的最近记录。
pub(crate) fn record(level: Level, message: impl Into<String>) {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let timestamp = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    );
    let mut store = history_store()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    load_history(&mut store);
    store.entries.push_back(Entry {
        timestamp,
        level,
        message: message.into(),
    });
    while store.entries.len() > MAX_ENTRIES {
        store.entries.pop_front();
    }
    persist_history(&store);
}

fn snapshot() -> Vec<Entry> {
    let mut store = history_store()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    load_history(&mut store);
    store.entries.iter().cloned().collect()
}

pub(crate) fn open(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(760.0), px(560.0)), cx);
    let handle = cx
        .open_window(rumark_window_options(bounds), |window, cx| {
            cx.new(|cx| NotificationsWindow::new(window, cx))
        })
        .expect("notification window should open");
    handle
        .update(cx, |_, window, _| window.activate_window())
        .expect("newly opened notification window should be updateable");
}

struct NotificationsWindow {
    focus_handle: FocusHandle,
    refresh_task: Task<()>,
}

impl NotificationsWindow {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let refresh_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            focus_handle,
            refresh_task,
        }
    }

    fn clear(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut store = history_store()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        load_history(&mut store);
        store.entries.clear();
        persist_history(&store);
        cx.notify();
    }

    fn copy(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let text = snapshot()
            .iter()
            .map(|entry| {
                format!(
                    "{} [{}] {}",
                    entry.timestamp,
                    entry.level.label(),
                    entry.message
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

impl Render for NotificationsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _keep_task_alive = &self.refresh_task;
        let theme = Theme::global(cx).clone();
        let i18n = cx.global::<I18nManager>().snapshot();
        let title = i18n.t("message_history_title", &[]);
        window.set_window_title(format!("Rumark - {title}").as_str());
        let entries = snapshot();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .key_context("Notifications")
            .track_focus(&self.focus_handle)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .p(px(ThemeDimensions::DEFAULT.dialog_padding))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .child(
                                Button::new("notifications-copy")
                                    .label(i18n.t("message_history_copy", &[]))
                                    .on_click(cx.listener(Self::copy)),
                            )
                            .child(
                                Button::new("notifications-clear")
                                    .label(i18n.t("message_history_clear", &[]))
                                    .on_click(cx.listener(Self::clear)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scrollbar()
                    .p(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .children(entries.into_iter().map(|entry| {
                        let color = match entry.level {
                            Level::Info => theme.foreground,
                            Level::Warn => theme.warning,
                            Level::Error => Hsla::from(rgba(0xef4444ff)),
                        };
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .text_size(px(12.0))
                            .font_family("monospace")
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(theme.muted_foreground)
                                    .child(entry.timestamp),
                            )
                            .child(
                                div()
                                    .w(px(48.0))
                                    .flex_shrink_0()
                                    .text_color(color)
                                    .child(entry.level.label()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(theme.foreground)
                                    .child(entry.message),
                            )
                    }))
                    .when(entries_is_empty(), |this| {
                        this.child(
                            div()
                                .p(px(16.0))
                                .text_color(theme.muted_foreground)
                                .child(i18n.t("message_history_empty", &[])),
                        )
                    }),
            )
    }
}

fn entries_is_empty() -> bool {
    snapshot().is_empty()
}
