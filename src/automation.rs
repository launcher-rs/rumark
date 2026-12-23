//! 外部自动化：把 Rumark 动作注册成命令，并可选启动本机控制通道。
//!
//! 控制通道是 rgpui 提供的 TCP JSON-RPC（带密钥校验），外部脚本 / AI 客户端
//! 可以列出命令并调用 `command.dispatch`，等价于在界面里触发同一个动作。
//! 默认不监听：`rumark --control-channel` 才启动，并把地址与密钥写入配置目录
//! 的 `control-channel.json` 供外部工具发现。

use rgpui::commands::{CommandDescriptor, RemoteExposure};

/// 注册一条可远程调用的无参命令。
fn remote_command(id: &str, label: &str) -> CommandDescriptor {
    CommandDescriptor::new(id, label)
        .with_category("Rumark")
        .with_remote_exposure(RemoteExposure::Allowed)
}

fn show_git_panel() -> CommandDescriptor {
    remote_command("rumark::ShowGitPanel", "Git 面板")
}

fn show_version_history() -> CommandDescriptor {
    remote_command("rumark::ShowVersionHistory", "版本历史")
}

fn show_attachments() -> CommandDescriptor {
    remote_command("rumark::ShowAttachments", "附件管理")
}

fn save_document() -> CommandDescriptor {
    remote_command("rumark::SaveDocument", "保存文档")
}

fn toggle_view_mode() -> CommandDescriptor {
    remote_command("rumark::ToggleViewMode", "切换视图模式")
}

fn toggle_workspace() -> CommandDescriptor {
    remote_command("rumark::ToggleWorkspace", "切换工作区")
}

fn toggle_focus_mode() -> CommandDescriptor {
    remote_command("rumark::ToggleFocusMode", "专注模式")
}

fn toggle_typewriter_mode() -> CommandDescriptor {
    remote_command("rumark::ToggleTypewriterMode", "打字机模式")
}

fn open_preferences() -> CommandDescriptor {
    remote_command("rumark::OpenPreferences", "偏好设置")
}

fn show_about() -> CommandDescriptor {
    remote_command("rumark::ShowAbout", "关于 Rumark")
}

rgpui::register_command!(show_git_panel);
rgpui::register_command!(show_version_history);
rgpui::register_command!(show_attachments);
rgpui::register_command!(save_document);
rgpui::register_command!(toggle_view_mode);
rgpui::register_command!(toggle_workspace);
rgpui::register_command!(toggle_focus_mode);
rgpui::register_command!(toggle_typewriter_mode);
rgpui::register_command!(open_preferences);
rgpui::register_command!(show_about);

/// 控制通道句柄：保存在全局状态里，进程存活期间保持监听。
struct ControlChannelState {
    /// 持有通道以保持监听（drop 即停止）。
    _channel: Option<rgpui::control_channel::ControlChannel>,
}

impl rgpui::Global for ControlChannelState {}

/// 启动本机控制通道，并把地址 / 密钥写入配置目录供外部工具发现。
pub(crate) fn start_control_channel(cx: &mut rgpui::App) {
    let options = rgpui::control_channel::ControlChannelOptions::default();
    let channel = match cx.start_control_channel(options) {
        Ok(channel) => channel,
        Err(err) => {
            eprintln!("control channel failed to start: {err:#}");
            return;
        }
    };
    let addr = channel.addr();
    let key = channel.key().to_string();
    eprintln!("control channel listening on {addr} (key: {key})");
    if let Ok(dirs) = crate::config::RumarkConfigDirs::from_system() {
        let payload = format!("{{\"addr\":\"{addr}\",\"key\":\"{key}\"}}\n");
        let _ = crate::atomic_file::write_text(&dirs.control_channel_file(), &payload);
    }
    cx.set_global(ControlChannelState {
        _channel: Some(channel),
    });
}

#[cfg(test)]
mod tests {
    use rgpui::commands::{CommandRegistry, RemoteExposure};

    #[test]
    fn rumark_commands_are_registered_and_remotely_exposed() {
        let registry = CommandRegistry::global();
        for id in [
            "rumark::ShowGitPanel",
            "rumark::ShowVersionHistory",
            "rumark::SaveDocument",
        ] {
            let descriptor = registry.get(id).unwrap_or_else(|| panic!("缺少命令 {id}"));
            assert_eq!(descriptor.remote_exposure(), RemoteExposure::Allowed);
            assert_eq!(descriptor.category().map(|c| c.as_ref()), Some("Rumark"));
        }
    }
}
