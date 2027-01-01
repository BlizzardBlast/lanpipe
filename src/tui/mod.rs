mod render;
mod snapshot;

use std::collections::VecDeque;
use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::cursor::Hide;
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::broadcast::error::TryRecvError;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::lifecycle::ShutdownReason;
use crate::net::tty::{
    KEY_POLL_INTERVAL, KeyAction, RawModeGuard, map_key_event, write_stderr_line,
};
use crate::state::AppState;

pub use render::render_dashboard;
use snapshot::format_server_event;
pub use snapshot::{
    CachedQr, MAX_RECENT_EVENTS, TuiSnapshot, format_human_bytes, push_recent_event,
};

static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns `true` while the live alternate-screen Ratatui dashboard owns `stderr` (`CR-P2-008`).
#[must_use]
pub fn is_tui_active() -> bool {
    TUI_ACTIVE.load(Ordering::Acquire)
}

pub(crate) fn clear_tui_active() {
    TUI_ACTIVE.store(false, Ordering::Release);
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
        // Mark TUI active before entering the alternate screen so concurrent stderr logs
        // cannot scribble onto the alternate screen before Ratatui's initial draw.
        TUI_ACTIVE.store(true, Ordering::Release);
        if let Err(err) = execute!(io::stderr(), EnterAlternateScreen) {
            TUI_ACTIVE.store(false, Ordering::Release);
            return Err(err);
        }
        if let Err(err) = execute!(io::stderr(), Hide) {
            let _ = execute!(io::stderr(), LeaveAlternateScreen);
            TUI_ACTIVE.store(false, Ordering::Release);
            return Err(err);
        }
        let backend = CrosstermBackend::new(io::stderr());
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self {
                terminal,
                _raw: raw,
            }),
            Err(err) => {
                let _ = execute!(io::stderr(), crossterm::cursor::Show, LeaveAlternateScreen);
                TUI_ACTIVE.store(false, Ordering::Release);
                Err(err)
            }
        }
    }
}

struct ShutdownOnExitGuard {
    lifecycle: crate::lifecycle::LifecycleCoordinator,
}

impl Drop for ShutdownOnExitGuard {
    fn drop(&mut self) {
        if !self.lifecycle.cancel_token().is_cancelled() {
            self.lifecycle.initiate_shutdown(ShutdownReason::HostSignal);
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.terminal.show_cursor();
        let mut stderr = io::stderr();
        let _ = execute!(stderr, LeaveAlternateScreen);
        let _ = io::Write::flush(&mut stderr);
        TUI_ACTIVE.store(false, Ordering::Release);
    }
}

/// Spawns the live Ratatui dashboard strictly on `stderr` (`FR-7.3`).
/// Performs terminal setup inside `spawn_blocking` so Tokio workers never block.
/// Join the returned handle before printing final shutdown output so the normal screen
/// is guaranteed restored first.
pub async fn spawn_tui_dashboard(
    state: Arc<AppState>,
    workspace_port: u16,
    mdns_host: Option<String>,
    show_wsl2_warning: bool,
    on_nic_switch: Option<Arc<dyn Fn(IpAddr) + Send + Sync>>,
) -> io::Result<JoinHandle<()>> {
    let (ready_tx, ready_rx) = oneshot::channel::<io::Result<()>>();
    let mut events_rx = state.events.subscribe();
    let cancel = state.lifecycle.cancel_token();
    let started_at = Instant::now();

    let handle = tokio::task::spawn_blocking(move || {
        let mut guard = match TerminalGuard::enter() {
            Ok(g) => {
                let _ = ready_tx.send(Ok(()));
                g
            }
            Err(err) => {
                let _ = ready_tx.send(Err(err));
                return;
            }
        };
        let _shutdown_guard = ShutdownOnExitGuard {
            lifecycle: state.lifecycle.clone(),
        };

        let mut recent = VecDeque::with_capacity(MAX_RECENT_EVENTS);
        let mut cached_qr: Option<CachedQr> = None;
        let mut last_draw = Instant::now();
        let mut force_draw = true;
        let mut terminal_err: Option<io::Error> = None;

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

            if force_draw || dirty || last_draw.elapsed() >= TUI_REFRESH_INTERVAL {
                let snap = TuiSnapshot::capture(
                    &state,
                    workspace_port,
                    mdns_host.as_deref(),
                    &recent,
                    started_at.elapsed(),
                    &mut cached_qr,
                    show_wsl2_warning,
                );
                if let Err(err) = guard.terminal.draw(|frame| render_dashboard(frame, &snap)) {
                    terminal_err = Some(err);
                    break;
                }
                last_draw = Instant::now();
                force_draw = false;
            }

            match event::poll(KEY_POLL_INTERVAL) {
                Ok(true) => match event::read() {
                    Ok(Event::Key(key)) => match map_key_event(key, true) {
                        KeyAction::CycleNic
                            if state.config.bind_ip.is_unspecified()
                                && state.network.candidate_count() > 1 =>
                        {
                            if let Some(ip) = state.network.cycle_next_ip()
                                && let Some(ref cb) = on_nic_switch
                            {
                                cb(ip);
                            }
                            force_draw = true;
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
                        force_draw = true;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        terminal_err = Some(err);
                        break;
                    }
                },
                Ok(false) => {}
                Err(err) => {
                    terminal_err = Some(err);
                    break;
                }
            }
        }

        drop(guard);
        if let Some(err) = terminal_err
            && !cancel.is_cancelled()
        {
            write_stderr_line(&format!(
                "warning: terminal input error in --tui ({err}); shutting down session"
            ));
            state
                .lifecycle
                .initiate_shutdown(ShutdownReason::HostSignal);
        }
    });

    match ready_rx.await {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(err)) => {
            let _ = handle.await;
            Err(err)
        }
        Err(_) => {
            let _ = handle.await;
            Err(io::Error::other("TUI setup task terminated unexpectedly"))
        }
    }
}
