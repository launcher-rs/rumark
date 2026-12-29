//! Unix / WSL 终端能力探测：直接读原始 tty 应答，避免 crossterm 吞掉查询响应。
//!
//! `rgpui-tui` 的 Unix 侧探测使用 `crossterm::event::poll()` + `stdin::read()`，
//! 但 crossterm 0.29 的 `poll()` 会先把 fd 上的字节读进内部解析器；DA1
//! (`CSI c`) 与字体尺寸 (`CSI 16 t`) 这类终端应答不会转成 `InternalEvent`，
//! 原始字节就此丢失，最终探测超时退回 `Text` 模式——图片只剩 `▀` 半块字符，
//! 在 WSL + Windows Terminal 下明显不如 Windows 原生 SixelHybrid 清晰。
//!
//! 这里在启动 TUI 前临时切 raw mode，用 `libc::poll` + `libc::read` 直接读取
//! 应答字节，再把结果通过 `RGPUI_TUI_MODE` / `RGPUI_TUI_CELL` 交给框架；
//! 框架探测到显式变量后会跳过自身有问题的 Unix 探测，不会重复发查询。

#[cfg(not(target_os = "windows"))]
use std::{
    io::{IsTerminal as _, Write as _},
    time::{Duration, Instant},
};

/// 主动探测到的终端图形能力。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "windows", allow(dead_code))]
struct ProbedCaps {
    /// DA1 应答含 Sixel 参数 `4`。
    sixel: bool,
    /// Kitty graphics 查询应答 `OK`。
    kitty: bool,
    /// `CSI 16 t` 应答的字符格像素尺寸 `(cell_w, cell_h)`。
    font_size: Option<(usize, usize)>,
}

/// 在 Unix/WSL 启动 TUI 前探测真实终端能力，并把结果写入框架识别的环境变量。
#[cfg(not(target_os = "windows"))]
pub(crate) fn configure_unix_tui_render_mode() {
    if std::env::var_os("RGPUI_TUI_MODE").is_some()
        || std::env::var_os("TMUX").is_some()
        || std::env::var_os("STY").is_some()
        || matches!(
            std::env::var("RGPUI_TUI_PROBE").as_deref(),
            Ok("0" | "false" | "off")
        )
        || !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
    {
        return;
    }

    let caps = probe_raw();
    if std::env::var_os("RGPUI_TUI_DEBUG").is_some() {
        eprintln!("[rumark] unix tty capability probe = {caps:?}");
    }
    // KGP 优先于 Sixel（Kitty / WezTerm / Ghostty 等）；Windows Terminal 命中 Sixel。
    if caps.kitty {
        unsafe { std::env::set_var("RGPUI_TUI_MODE", "hybrid") };
    } else if caps.sixel {
        unsafe { std::env::set_var("RGPUI_TUI_MODE", "sixel-hybrid") };
    }
    // 字符格物理像素尺寸用于 Sixel/KGP 1:1 落格，避免默认 10×20 造成缩放发虚。
    if let Some((w, h)) = caps.font_size {
        unsafe { std::env::set_var("RGPUI_TUI_CELL", format!("{w}x{h}")) };
    }
}

/// 临时切 raw mode 后发查询并直接读原始应答字节，退出前必定恢复原始终端设置。
#[cfg(not(target_os = "windows"))]
fn probe_raw() -> ProbedCaps {
    const QUERY: &[u8] = concat!(
        "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\", // Kitty graphics 查询
        "\x1b[c",                                     // DA1：Sixel 能力
        "\x1b[16t",                                   // 字符格像素尺寸
        "\x1b[5n",                                    // DSR：应答结束标记
    )
    .as_bytes();

    unsafe {
        let mut original: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut original) != 0 {
            return ProbedCaps::default();
        }
        let mut raw = original;
        libc::cfmakeraw(&mut raw);
        if libc::tcsetattr(0, libc::TCSANOW, &raw) != 0 {
            return ProbedCaps::default();
        }
        let caps = query_and_read(QUERY);
        // 即使查询过程失败也要恢复 cooked mode。
        libc::tcsetattr(0, libc::TCSANOW, &original);
        caps
    }
}

/// 写出查询序列并在 150ms 内非阻塞收集应答。
#[cfg(not(target_os = "windows"))]
fn query_and_read(query: &[u8]) -> ProbedCaps {
    {
        let mut stdout = std::io::stdout();
        if stdout.write_all(query).is_err() || stdout.flush().is_err() {
            return ProbedCaps::default();
        }
    }
    let deadline = Instant::now() + Duration::from_millis(150);
    let mut response = Vec::with_capacity(256);
    let mut buf = [0u8; 128];
    while Instant::now() < deadline {
        let mut pfd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 10) };
        if ready <= 0 {
            continue;
        }
        if pfd.revents & libc::POLLIN == 0 {
            break;
        }
        let read = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        if read <= 0 {
            break;
        }
        response.extend_from_slice(&buf[..read as usize]);
        if response.ends_with(b"\x1b[0n") {
            break;
        }
    }
    parse_caps(&response)
}

/// 解析终端应答字节。
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn parse_caps(response: &[u8]) -> ProbedCaps {
    let text = String::from_utf8_lossy(response);
    ProbedCaps {
        sixel: parse_sixel_da1(&text),
        kitty: text.contains("\x1b_Gi=31;OK") || text.contains("_Gi=31;OK"),
        font_size: parse_font_size(&text),
    }
}

/// 解析 DA1 应答中的 Sixel 参数 `4`（如 `ESC [ ? 62 ; 4 ; 22 c`）。
fn parse_sixel_da1(response: &str) -> bool {
    let Some(start) = response.find("\x1b[?") else {
        return false;
    };
    let rest = &response[start + 3..];
    let Some(end) = rest.find('c') else {
        return false;
    };
    rest[..end].split(';').any(|param| param.trim() == "4")
}

/// 解析 `CSI 16 ; t ; W ; H t` 或 `CSI 16 ; W ; H t` 的字体像素尺寸。
fn parse_font_size(response: &str) -> Option<(usize, usize)> {
    let start = response.find("\x1b[16;")? + 5;
    let rest = response[start..]
        .strip_prefix("t;")
        .unwrap_or(&response[start..]);
    let end = rest.find('t')?;
    let mut numbers: Vec<usize> = rest[..end]
        .split(';')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    if numbers.first() == Some(&0) {
        numbers.remove(0);
    }
    if numbers.len() < 2 {
        return None;
    }
    let (w, h) = (numbers[numbers.len() - 2], numbers[numbers.len() - 1]);
    ((4..=64).contains(&w) && (8..=128).contains(&h)).then_some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_terminal_sixel_and_cell_size_response() {
        // Windows Terminal 通过 WSL ConPTY 透传的真实应答形态。
        let response = b"\x1b[?62;4;22;28c\x1b[16;t;9;19t\x1b[0n";
        assert_eq!(
            parse_caps(response),
            ProbedCaps {
                sixel: true,
                kitty: false,
                font_size: Some((9, 19)),
            }
        );
    }

    #[test]
    fn parses_kitty_graphics_response() {
        let response = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[16;t;10;20t\x1b[0n";
        assert_eq!(
            parse_caps(response),
            ProbedCaps {
                sixel: false,
                kitty: true,
                font_size: Some((10, 20)),
            }
        );
    }

    #[test]
    fn empty_response_falls_back_to_default() {
        assert_eq!(parse_caps(b""), ProbedCaps::default());
    }
}
