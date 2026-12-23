mod render;
mod snapshot;

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::broadcast::error::TryRecvError;
use tokio::task::JoinHandle;

use crate::lifecycle::ShutdownReason;
use crate::net::tty::{KEY_POLL_INTERVAL, KeyAction, RawModeGuard, map_key_event};
use crate::state::AppState;

pub use render::render_dashboard;
use snapshot::format_server_event;
pub use snapshot::{MAX_RECENT_EVENTS, TuiSnapshot, format_human_bytes, push_recent_event};

static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns `true` while the live alternate-screen Ratatui dashboard owns `stderr` (`CR-P2-008`).
#[must_use]
pub fn is_tui_active() -> bool {
    TUI_ACTIVE.load(Ordering::Acquire)
}

pub const TUI_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<io::Stderr>>,
    // Dropped after `Drop::drop` restores cursor/alternate screen so raw mode is active
    // during teardown and `RAW_MODE_ACTIVE` remains in sync (`CR-P2-007`).
    _raw: RawModeGuard,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        let raw = RawModeGuard::enter()?;
        let mut stderr = io::stderr();
        execute!(stderr, EnterAlternateScreen, Hide)?;
        let backend = CrosstermBackend::new(io::stderr());
        match Terminal::new(backend) {
            Ok(terminal) => {
                TUI_ACTIVE.store(true, Ordering::Release);
                Ok(Self {
                    terminal,
                    _raw: raw,
                })
            }
            Err(err) => {
                let _ = execute!(io::stderr(), Show, LeaveAlternateScreen);
                Err(err)
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        TUI_ACTIVE.store(false, Ordering::Release);
        let _ = self.terminal.show_cursor();
        let _ = execute!(io::stderr(), Show, LeaveAlternateScreen);
    }
}

/// Spawns the live Ratatui dashboard strictly on `stderr` (`FR-7.3`).
/// Join the returned handle before printing final shutdown output so the normal screen
/// is guaranteed restored first.
pub fn spawn_tui_dashboard(
    state: Arc<AppState>,
    workspace_port: u16,
    mdns_host: Option<String>,
) -> io::Result<JoinHandle<()>> {
    let mut guard = TerminalGuard::enter()?;
    let mut events_rx = state.events.subscribe();
    let cancel = state.lifecycle.cancel_token();
    let started_at = Instant::now();

    let handle = tokio::task::spawn_blocking(move || {
        let mut recent = VecDeque::with_capacity(MAX_RECENT_EVENTS);
        let mut cached_qr: Option<(String, Vec<String>)> = None;
        let mut last_draw = Instant::now()
            .checked_sub(TUI_REFRESH_INTERVAL)
            .unwrap_or_else(Instant::now);

        while !cancel.is_cancelled() {
            let mut dirty = false;
            loop {
                match events_rx.try_recv() {
                    Ok(evt) => {
                        push_recent_event(&mut recent, format_server_event(&evt));
                        dirty = true;
                    }
                    Err(TryRecvError::Lagged(skipped)) => {
                        push_recent_event(&mut recent, format!("... skipped {skipped} events"));
                        dirty = true;
                    }
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }

            if dirty || last_draw.elapsed() >= TUI_REFRESH_INTERVAL {
                let recent_slice: Vec<String> = recent.iter().cloned().collect();
                let snap = TuiSnapshot::capture(
                    &state,
                    workspace_port,
                    mdns_host.as_deref(),
                    &recent_slice,
                    started_at.elapsed(),
                    &mut cached_qr,
                );
                let _ = guard.terminal.draw(|frame| render_dashboard(frame, &snap));
                last_draw = Instant::now();
            }

            match event::poll(KEY_POLL_INTERVAL) {
                Ok(true) => match event::read() {
                    Ok(Event::Key(key)) => match map_key_event(key, true) {
                        KeyAction::CycleNic
                            if state.config.bind_ip.is_unspecified()
                                && state.network.candidates().len() > 1 =>
                        {
                            let _ = state.network.cycle_next();
                            last_draw = Instant::now()
                                .checked_sub(TUI_REFRESH_INTERVAL)
                                .unwrap_or_else(Instant::now);
                        }
                        KeyAction::Quit => {
                            state
                                .lifecycle
                                .initiate_shutdown(ShutdownReason::HostSignal);
                            break;
                        }
                        _ => {}
                    },
                    Ok(Event::Resize(_, _)) => {
                        last_draw = Instant::now()
                            .checked_sub(TUI_REFRESH_INTERVAL)
                            .unwrap_or_else(Instant::now);
                    }
                    Ok(_) => {}
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
        // `guard` drops here, restoring cursor, alternate screen, and cooked mode.
    });

    Ok(handle)
}
