use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use crate::lifecycle::ShutdownReason;
use crate::net::qr::{StartupBannerInfo, build_join_url, print_nic_switch_banner_stderr};
use crate::state::AppState;

pub const KEY_POLL_INTERVAL: Duration = Duration::from_millis(100);

static RAW_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    CycleNic,
    Quit,
    None,
}

/// Sanitizes untrusted peer/upload-supplied labels before displaying them in a terminal
/// or Ratatui dashboard (`CR-P1-001`), neutralizing ASCII, C1 control/escape, and Unicode
/// bidirectional override/isolate characters.
#[must_use]
pub fn sanitize_terminal_label(raw: &str) -> String {
    raw.chars()
        .filter_map(|ch| {
            if matches!(ch, '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}') {
                Some(' ')
            } else if ch.is_control()
                || matches!(
                    ch,
                    '\u{061C}'
                        | '\u{200E}'
                        | '\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                )
            {
                None
            } else {
                Some(ch)
            }
        })
        .collect()
}

#[must_use]
pub fn is_raw_mode_active() -> bool {
    RAW_MODE_ACTIVE.load(Ordering::Acquire)
}

/// Writes a single line to `stderr`, suppressing while the alternate-screen TUI owns it
/// and normalizing `\n` -> `\r\n` when raw mode is active on Unix (`CR-P1-002`).
pub fn write_stderr_line(msg: &str) {
    if crate::tui::is_tui_active() {
        return;
    }
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    if is_raw_mode_active() {
        for (i, line) in msg.split('\n').enumerate() {
            if i > 0 {
                let _ = handle.write_all(b"\r\n");
            }
            let _ = handle.write_all(line.strip_suffix('\r').unwrap_or(line).as_bytes());
        }
        let _ = handle.write_all(b"\r\n");
    } else {
        let _ = writeln!(handle, "{msg}");
    }
    let _ = handle.flush();
}

/// Pure key-event mapper shared by the plain `Tab` NIC switcher and `--tui` dashboard.
#[must_use]
pub fn map_key_event(event: KeyEvent, allow_q_quit: bool) -> KeyAction {
    if event.kind != KeyEventKind::Press {
        return KeyAction::None;
    }

    if matches!(event.code, KeyCode::Char('c') | KeyCode::Char('C'))
        && event.modifiers.contains(KeyModifiers::CONTROL)
    {
        return KeyAction::Quit;
    }

    let has_ctrl_or_alt = event
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if has_ctrl_or_alt {
        return KeyAction::None;
    }

    match event.code {
        KeyCode::Tab => KeyAction::CycleNic,
        KeyCode::Char('q') | KeyCode::Char('Q') if allow_q_quit => KeyAction::Quit,
        _ => KeyAction::None,
    }
}

/// RAII guard restoring terminal cooked mode unconditionally on scope exit or panic.
pub struct RawModeGuard {
    active: bool,
}

impl RawModeGuard {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        RAW_MODE_ACTIVE.store(true, Ordering::Release);
        Ok(Self { active: true })
    }

    /// Temporarily leaves raw mode while writing multi-line output to `stderr` so Unix
    /// terminals process `\n` as CRLF cleanly without staircase rendering (`CR-P1-002`).
    pub fn suspend_during<F: FnOnce()>(&mut self, f: F) {
        if self.active {
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::Release);
        }
        f();
        if self.active {
            RAW_MODE_ACTIVE.store(true, Ordering::Release);
            if enable_raw_mode().is_err() {
                RAW_MODE_ACTIVE.store(false, Ordering::Release);
                self.active = false;
            }
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = disable_raw_mode();
            RAW_MODE_ACTIVE.store(false, Ordering::Release);
        }
    }
}

/// Failsafe terminal restoration invoked before process exit in case a background
/// task holding `RawModeGuard` or `TerminalGuard` timed out during shutdown.
pub fn ensure_terminal_restored() {
    if crate::tui::is_tui_active() {
        let mut stderr = io::stderr();
        let _ = crossterm::execute!(
            stderr,
            crossterm::cursor::Show,
            crossterm::terminal::LeaveAlternateScreen
        );
        let _ = stderr.flush();
        crate::tui::clear_tui_active();
    }
    if is_raw_mode_active() {
        let _ = disable_raw_mode();
        RAW_MODE_ACTIVE.store(false, Ordering::Release);
    }
}

/// Formats sanitized `"Preview [...]: <url> -> <target>"` summary lines for `stderr`.
#[must_use]
pub fn format_proxy_summary_lines(state: &AppState, active_ip: std::net::IpAddr) -> Vec<String> {
    let scheme = if state.config.tls { "https" } else { "http" };
    let host = crate::net::interfaces::format_host_ip(active_ip);
    let proxies: Vec<(String, u16, String, u16)> = state
        .proxies
        .read()
        .iter()
        .map(|p| {
            (
                p.name.clone(),
                p.lan_port,
                p.upstream_host.clone(),
                p.upstream_port,
            )
        })
        .collect();
    proxies
        .into_iter()
        .map(|(name, lan_port, up_host, up_port)| {
            let safe_name = sanitize_terminal_label(&name);
            let safe_target = crate::net::interfaces::format_host_port(
                &sanitize_terminal_label(&up_host),
                up_port,
            );
            format!("Preview [{safe_name}]: {scheme}://{host}:{lan_port}/ -> {safe_target}")
        })
        .collect()
}

#[must_use]
pub fn can_read_interactive_keys() -> bool {
    if !io::stderr().is_terminal() {
        return false;
    }
    #[cfg(windows)]
    {
        // On Windows consoles, crossterm reads the console input handle rather than /dev/tty;
        // avoid enabling raw mode when stdin is piped (`cmd | lanpipe`).
        io::stdin().is_terminal()
    }
    #[cfg(not(windows))]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .is_ok()
    }
}

/// Spawns the lightweight `Tab` LAN interface switcher (`FR-2.2`) for non-TUI interactive sessions
/// bound to `0.0.0.0` with multiple viable LAN candidates.
pub fn spawn_plain_nic_switcher(
    state: Arc<AppState>,
    workspace_port: u16,
    mdns_host: Option<String>,
    interactive_tty: bool,
    on_switch: Option<Arc<dyn Fn(std::net::IpAddr) + Send + Sync>>,
) -> Option<tokio::task::JoinHandle<()>> {
    if state.config.quiet
        || crate::tui::is_tui_active()
        || !state.config.bind_ip.is_unspecified()
        || state.network.candidate_count() <= 1
        || !interactive_tty
    {
        return None;
    }

    let cancel = state.lifecycle.cancel_token();
    let tracker = state.lifecycle.tracker().clone();
    Some(tracker.spawn_blocking(move || {
        let Ok(mut raw_guard) = RawModeGuard::enter() else {
            return;
        };

        while !cancel.is_cancelled() {
            match event::poll(KEY_POLL_INTERVAL) {
                Ok(true) => match event::read() {
                    Ok(Event::Key(key)) => match map_key_event(key, false) {
                        KeyAction::CycleNic => {
                            let Some(active_ip) = state.network.cycle_next_ip() else {
                                continue;
                            };
                            let active_iface = state.network.active_iface_name();
                            if let Some(ref cb) = on_switch {
                                cb(active_ip);
                            }
                            let join_url = build_join_url(
                                state.config.tls,
                                active_ip,
                                workspace_port,
                                state.auth.join_token(),
                            );
                            let banner = StartupBannerInfo::from_session(
                                &state.config,
                                active_ip,
                                active_iface,
                                workspace_port,
                                &join_url,
                                state.network.candidate_count(),
                            )
                            .with_mdns_host(mdns_host.as_deref());
                            let summary_lines = format_proxy_summary_lines(&state, active_ip);
                            raw_guard.suspend_during(|| {
                                let _ = print_nic_switch_banner_stderr(&banner);
                                for line in &summary_lines {
                                    write_stderr_line(line);
                                }
                            });
                        }
                        KeyAction::Quit => {
                            state
                                .lifecycle
                                .initiate_shutdown(ShutdownReason::HostSignal);
                            break;
                        }
                        KeyAction::None => {}
                    },
                    Ok(_) => {}
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, kind)
    }

    #[test]
    fn maps_tab_ctrl_c_and_optional_q_press_events_only() {
        assert_eq!(
            map_key_event(
                key(KeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Press),
                false
            ),
            KeyAction::CycleNic
        );
        assert_eq!(
            map_key_event(
                key(KeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Release),
                true
            ),
            KeyAction::None
        );
        assert_eq!(
            map_key_event(
                key(KeyCode::Tab, KeyModifiers::CONTROL, KeyEventKind::Press),
                true
            ),
            KeyAction::None
        );
        assert_eq!(
            map_key_event(
                key(
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ),
                false
            ),
            KeyAction::Quit
        );
        assert_eq!(
            map_key_event(
                key(KeyCode::Char('q'), KeyModifiers::NONE, KeyEventKind::Press),
                false
            ),
            KeyAction::None
        );
        assert_eq!(
            map_key_event(
                key(KeyCode::Char('q'), KeyModifiers::NONE, KeyEventKind::Press),
                true
            ),
            KeyAction::Quit
        );
    }

    #[test]
    fn sanitizes_ascii_and_c1_control_characters() {
        assert_eq!(sanitize_terminal_label("iPhone Safari"), "iPhone Safari");
        let sanitized = sanitize_terminal_label("\x1b[31mevil\x1b[0m\r\nnext\u{009b}2J\tfile");
        assert!(!sanitized.chars().any(char::is_control));
        assert!(sanitized.contains("evil"));
        assert!(sanitized.contains("next"));
        assert!(sanitized.contains("file"));
    }
}
