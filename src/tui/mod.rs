use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns `true` while the live alternate-screen Ratatui dashboard owns `stderr` (`CR-P2-008`).
#[must_use]
pub fn is_tui_active() -> bool {
    TUI_ACTIVE.load(Ordering::Acquire)
}

use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Gauge, List, ListItem, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use time::OffsetDateTime;
use tokio::sync::broadcast::error::TryRecvError;
use tokio::task::JoinHandle;

use crate::auth::PeerInfo;
use crate::lifecycle::ShutdownReason;
use crate::net::diag::{NO_CONNECTION_HINT, NO_CONNECTION_HINT_DELAY};
use crate::net::interfaces::format_host_ip;
use crate::net::qr::{build_join_url, format_mode_labels, render_qr_string};
use crate::net::tty::{
    KEY_POLL_INTERVAL, KeyAction, RawModeGuard, map_key_event, sanitize_terminal_label,
};
use crate::state::{AppState, ProxyStatus, ServerEvent};
use crate::transfer::ActiveUploadSnapshot;

pub const MAX_RECENT_EVENTS: usize = 20;
pub const TUI_REFRESH_INTERVAL: Duration = Duration::from_millis(250);

/// Pure read-only snapshot rendered by [`render_dashboard`].
#[derive(Debug, Clone)]
pub struct TuiSnapshot {
    pub version: &'static str,
    pub modes: Vec<String>,
    pub read_only: bool,
    pub tls: bool,
    pub active_iface: String,
    pub nic_index: usize,
    pub nic_count: usize,
    pub can_cycle_nic: bool,
    pub join_url: String,
    pub mdns_url: Option<String>,
    pub qr_lines: Vec<String>,
    pub no_qr: bool,
    pub ttl_remaining: Option<String>,
    pub peers: Vec<PeerInfo>,
    pub active_uploads: Vec<ActiveUploadSnapshot>,
    pub received_count: usize,
    pub shared_count: usize,
    pub scratchpad_count: usize,
    pub proxies: Vec<ProxyStatus>,
    pub recent_events: Vec<String>,
    pub show_no_conn_hint: bool,
}

impl TuiSnapshot {
    #[must_use]
    pub fn capture(
        state: &AppState,
        workspace_port: u16,
        mdns_host: Option<&str>,
        recent_events: &[String],
        elapsed: Duration,
        cached_qr: &mut Option<(String, Vec<String>)>,
    ) -> Self {
        let caps = state.config.capabilities;
        let modes = format_mode_labels(
            caps,
            state.config.send_paths.len(),
            state.config.proxies.len(),
        );

        let active_ip = state.network.active_ip();
        let host = format_host_ip(active_ip);
        let iface_name = state
            .network
            .active_candidate()
            .map_or("bind", |c| c.name.as_str());
        let active_iface = format!("{iface_name} ({host}:{workspace_port})");
        let nic_count = state.network.candidates().len();
        let nic_index = state.network.active_index();
        let can_cycle_nic = state.config.bind_ip.is_unspecified() && nic_count > 1;

        let join_url = build_join_url(
            state.config.tls,
            active_ip,
            workspace_port,
            state.auth.join_token(),
        );
        let mdns_url = mdns_host.map(|h| {
            let scheme = if state.config.tls { "https" } else { "http" };
            format!("{scheme}://{h}:{workspace_port}")
        });

        let qr_lines = if state.config.no_qr {
            Vec::new()
        } else {
            let matches_cache = cached_qr
                .as_ref()
                .is_some_and(|(cached_url, _)| cached_url == &join_url);
            if !matches_cache {
                let rendered = render_qr_string(&join_url)
                    .map(|raw| raw.lines().map(str::to_owned).collect::<Vec<_>>())
                    .unwrap_or_else(|err| vec![format!("(QR unavailable: {err})")]);
                *cached_qr = Some((join_url.clone(), rendered));
            }
            cached_qr
                .as_ref()
                .map(|(_, lines)| lines.clone())
                .unwrap_or_default()
        };

        let ttl_remaining = state.config.expires_at.map(|exp| {
            let now = OffsetDateTime::now_utc();
            let secs = (exp - now).whole_seconds().max(0);
            let mins = secs / 60;
            let rem = secs % 60;
            if mins >= 60 {
                format!("{}h {:02}m", mins / 60, mins % 60)
            } else {
                format!("{mins}m {rem:02}s")
            }
        });

        let peers = state.auth.list_peers();
        let active_uploads = state
            .uploads
            .as_ref()
            .map(|u| u.active_upload_snapshots())
            .unwrap_or_default();
        let received_count = state.received_files.read().len();
        let shared_count = state.resources.list_descriptors().len();
        let scratchpad_count = state.scratchpad.as_ref().map_or(0, |s| s.snapshot().len());
        let proxies = state.proxies.read().clone();
        let show_no_conn_hint =
            elapsed >= NO_CONNECTION_HINT_DELAY && !state.auth.has_any_peer_connected();

        Self {
            version: env!("CARGO_PKG_VERSION"),
            modes,
            read_only: state.config.read_only,
            tls: state.config.tls,
            active_iface,
            nic_index,
            nic_count,
            can_cycle_nic,
            join_url,
            mdns_url,
            qr_lines,
            no_qr: state.config.no_qr,
            ttl_remaining,
            peers,
            active_uploads,
            received_count,
            shared_count,
            scratchpad_count,
            proxies,
            recent_events: recent_events.to_vec(),
            show_no_conn_hint,
        }
    }
}

/// Appends an event line while maintaining a fixed ring capacity.
pub fn push_recent_event(ring: &mut VecDeque<String>, line: String) {
    while ring.len() >= MAX_RECENT_EVENTS {
        ring.pop_front();
    }
    ring.push_back(line);
}

/// Formats byte counts cleanly for upload gauges and activity summaries.
#[must_use]
pub fn format_human_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_server_event(event: &ServerEvent) -> String {
    match event {
        ServerEvent::ScratchpadAdded { item } => {
            format!("note +1 from {}", sanitize_terminal_label(&item.author))
        }
        ServerEvent::ScratchpadDeleted { .. } => "note deleted".to_owned(),
        ServerEvent::FilesUpdated { received } => {
            format!(
                "uploaded {} ({}) by {}",
                sanitize_terminal_label(&received.rel_path),
                format_human_bytes(received.size),
                sanitize_terminal_label(&received.uploaded_by)
            )
        }
        ServerEvent::ProxyHealth {
            name,
            lan_port,
            online,
        } => {
            let status = if *online { "online" } else { "offline" };
            format!(
                "proxy {} (:{lan_port}) -> {status}",
                sanitize_terminal_label(name)
            )
        }
        ServerEvent::SessionClosing { reason, .. } => {
            format!("session closing ({})", sanitize_terminal_label(reason))
        }
    }
}

fn styled_block(title: impl Into<String>) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
}

fn saturating_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Pure Ratatui renderer (`FR-7.3`) adapting cleanly across wide and narrow viewports.
pub fn render_dashboard(frame: &mut Frame<'_>, snap: &TuiSnapshot) {
    let area = frame.area();
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .split(area);

    render_header(frame, outer[0], snap);
    render_body(frame, outer[1], snap);
    render_footer(frame, outer[2], snap);
}

fn render_header(frame: &mut Frame<'_>, area: Rect, snap: &TuiSnapshot) {
    let mut spans = vec![
        Span::styled(
            format!(" lanpipe v{} ", snap.version),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("[{}] ", snap.modes.join(", "))),
    ];
    if snap.read_only {
        spans.push(Span::styled(
            "[READ-ONLY] ",
            Style::default().fg(Color::Yellow),
        ));
    }
    if snap.tls {
        spans.push(Span::styled("[TLS] ", Style::default().fg(Color::Green)));
    }
    if let Some(ref ttl) = snap.ttl_remaining {
        spans.push(Span::raw(format!("| TTL {ttl} ")));
    }
    spans.push(Span::raw(format!(
        "| Shared {}  Recv {}  Pad {}",
        snap.shared_count, snap.received_count, snap.scratchpad_count
    )));

    let header = Paragraph::new(Line::from(spans))
        .block(styled_block("Session"))
        .wrap(Wrap { trim: true });
    frame.render_widget(header, area);
}

fn render_body(frame: &mut Frame<'_>, area: Rect, snap: &TuiSnapshot) {
    if area.width >= 90 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(area);
        render_connect_pane(frame, cols[0], snap);
        render_activity_pane(frame, cols[1], snap);
    } else {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area);
        render_connect_pane(frame, rows[0], snap);
        render_activity_pane(frame, rows[1], snap);
    }
}

fn render_connect_pane(frame: &mut Frame<'_>, area: Rect, snap: &TuiSnapshot) {
    let block = styled_block("Connect");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut meta_lines = Vec::new();
    if snap.nic_count > 1 {
        meta_lines.push(Line::from(format!(
            "NIC [{}/{}]: {}",
            snap.nic_index.saturating_add(1),
            snap.nic_count,
            snap.active_iface
        )));
    } else {
        meta_lines.push(Line::from(format!("NIC: {}", snap.active_iface)));
    }
    meta_lines.push(Line::from(vec![
        Span::styled("Join URL: ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(snap.join_url.as_str()),
    ]));
    if let Some(ref mdns) = snap.mdns_url {
        meta_lines.push(Line::from(format!("mDNS: {mdns}")));
    }
    if snap.show_no_conn_hint {
        meta_lines.push(Line::from(Span::styled(
            NO_CONNECTION_HINT,
            Style::default().fg(Color::Yellow),
        )));
    }

    if snap.no_qr || snap.qr_lines.is_empty() {
        let meta = Paragraph::new(meta_lines).wrap(Wrap { trim: true });
        frame.render_widget(meta, inner);
        return;
    }

    // Reserve exact height for metadata and keep the QR region strictly unwrapped (`CR-P2-001`).
    let inner_width = usize::from(inner.width).max(1);
    let estimated_meta_rows: usize = meta_lines
        .iter()
        .map(|line| {
            let w = line.width().max(1);
            w.div_ceil(inner_width)
        })
        .sum();
    let meta_height = saturating_u16(estimated_meta_rows).min(inner.height);
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(meta_height),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner);

    let meta = Paragraph::new(meta_lines).wrap(Wrap { trim: true });
    frame.render_widget(meta, split[0]);

    let qr_area = split[2];
    let qr_width = snap
        .qr_lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);
    let qr_height = snap.qr_lines.len();

    if usize::from(qr_area.width) >= qr_width && usize::from(qr_area.height) >= qr_height {
        let qr_text: Vec<Line<'_>> = snap
            .qr_lines
            .iter()
            .map(|line| Line::from(line.as_str()))
            .collect();
        frame.render_widget(
            Paragraph::new(qr_text).style(Style::default().fg(Color::White).bg(Color::Black)),
            qr_area,
        );
    } else if qr_area.height > 0 {
        let fallback = Paragraph::new(Span::styled(
            "Expand terminal to display QR (or use Join URL above)",
            Style::default().fg(Color::DarkGray),
        ))
        .wrap(Wrap { trim: true });
        frame.render_widget(fallback, qr_area);
    }
}

fn render_activity_pane(frame: &mut Frame<'_>, area: Rect, snap: &TuiSnapshot) {
    let peer_height = if snap.peers.is_empty() {
        3
    } else {
        saturating_u16(snap.peers.len()).saturating_add(2).min(6)
    };
    let upload_height = if snap.active_uploads.is_empty() {
        3
    } else {
        saturating_u16(snap.active_uploads.len())
            .saturating_add(2)
            .min(8)
    };
    let proxy_height = if snap.proxies.is_empty() {
        3
    } else {
        saturating_u16(snap.proxies.len()).saturating_add(2).min(7)
    };
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(peer_height),
            Constraint::Length(upload_height),
            Constraint::Length(proxy_height),
            Constraint::Min(3),
        ])
        .split(area);

    // Peers
    let max_peer_rows = usize::from(sections[0].height.saturating_sub(2));
    let peer_items: Vec<ListItem<'_>> = if snap.peers.is_empty() {
        vec![ListItem::new(Span::styled(
            "No peers connected yet.",
            Style::default().fg(Color::DarkGray),
        ))]
    } else if max_peer_rows == 0 {
        Vec::new()
    } else if snap.peers.len() > max_peer_rows {
        if max_peer_rows == 1 {
            vec![ListItem::new(Span::styled(
                format!("{} peers connected", snap.peers.len()),
                Style::default().fg(Color::DarkGray),
            ))]
        } else {
            let visible = max_peer_rows - 1;
            let hidden = snap.peers.len() - visible;
            let mut items: Vec<ListItem<'_>> = snap
                .peers
                .iter()
                .take(visible)
                .map(|p| {
                    ListItem::new(format!(
                        "{} ({})",
                        sanitize_terminal_label(&p.peer_label),
                        sanitize_terminal_label(&p.peer_id)
                    ))
                })
                .collect();
            items.push(ListItem::new(Span::styled(
                format!("… +{hidden} more"),
                Style::default().fg(Color::DarkGray),
            )));
            items
        }
    } else {
        snap.peers
            .iter()
            .map(|p| {
                ListItem::new(format!(
                    "{} ({})",
                    sanitize_terminal_label(&p.peer_label),
                    sanitize_terminal_label(&p.peer_id)
                ))
            })
            .collect()
    };
    let peers_list =
        List::new(peer_items).block(styled_block(format!("Peers ({})", snap.peers.len())));
    frame.render_widget(peers_list, sections[0]);

    // Active Uploads
    if snap.active_uploads.is_empty() {
        let idle = Paragraph::new(Span::styled(
            "No active uploads.",
            Style::default().fg(Color::DarkGray),
        ))
        .block(styled_block("Uploads"));
        frame.render_widget(idle, sections[1]);
    } else {
        let upload_block = styled_block(format!("Uploads ({})", snap.active_uploads.len()));
        let inner = upload_block.inner(sections[1]);
        frame.render_widget(upload_block, sections[1]);

        let max_rows = usize::from(inner.height);
        if max_rows > 0 {
            let overflowing = snap.active_uploads.len() > max_rows;
            let visible_uploads = if overflowing && max_rows >= 2 {
                max_rows - 1
            } else if overflowing {
                0
            } else {
                snap.active_uploads.len().min(max_rows)
            };
            let total_rows = if overflowing {
                visible_uploads + 1
            } else {
                visible_uploads
            };
            let row_constraints: Vec<Constraint> =
                (0..total_rows).map(|_| Constraint::Length(1)).collect();
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints(row_constraints)
                .split(inner);
            for (upload, row) in snap
                .active_uploads
                .iter()
                .take(visible_uploads)
                .zip(rows.iter())
            {
                let ratio = if upload.total_bytes == 0 {
                    1.0
                } else {
                    (upload.committed_bytes as f64 / upload.total_bytes as f64).clamp(0.0, 1.0)
                };
                let pct = upload
                    .committed_bytes
                    .saturating_mul(100)
                    .checked_div(upload.total_bytes)
                    .unwrap_or(100)
                    .min(100);
                let safe_name = sanitize_terminal_label(&upload.name);
                let gauge = Gauge::default()
                    .ratio(ratio)
                    .gauge_style(Style::default().fg(Color::Cyan))
                    .label(format!(
                        "{safe_name}  {pct}% ({} / {})",
                        format_human_bytes(upload.committed_bytes),
                        format_human_bytes(upload.total_bytes)
                    ));
                frame.render_widget(gauge, *row);
            }
            if overflowing && let Some(last_row) = rows.get(visible_uploads) {
                let hidden = snap.active_uploads.len() - visible_uploads;
                let overflow_text = if visible_uploads == 0 {
                    format!("{hidden} active uploads")
                } else {
                    format!("… +{hidden} more active uploads")
                };
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        overflow_text,
                        Style::default().fg(Color::DarkGray),
                    )),
                    *last_row,
                );
            }
        }
    }

    // Proxies
    let proxy_items: Vec<ListItem<'_>> = if snap.proxies.is_empty() {
        vec![ListItem::new(Span::styled(
            "No proxied localhost ports.",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        snap.proxies
            .iter()
            .map(|p| {
                let (label, color) = if p.online {
                    ("ONLINE", Color::Green)
                } else {
                    ("OFFLINE", Color::DarkGray)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("[{label}] "), Style::default().fg(color)),
                    Span::raw(format!(
                        "{}: :{} -> :{}",
                        sanitize_terminal_label(&p.name),
                        p.lan_port,
                        p.upstream_port
                    )),
                ]))
            })
            .collect()
    };
    let proxy_list =
        List::new(proxy_items).block(styled_block(format!("Proxies ({})", snap.proxies.len())));
    frame.render_widget(proxy_list, sections[2]);

    // Recent Activity
    let event_items: Vec<ListItem<'_>> = if snap.recent_events.is_empty() {
        vec![ListItem::new(Span::styled(
            "Waiting for activity…",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        snap.recent_events
            .iter()
            .rev()
            .map(|line| ListItem::new(sanitize_terminal_label(line)))
            .collect()
    };
    let events_list = List::new(event_items).block(styled_block("Activity"));
    frame.render_widget(events_list, sections[3]);
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, snap: &TuiSnapshot) {
    let spans = if snap.can_cycle_nic {
        vec![
            Span::styled(
                "[Tab]",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" Switch NIC   "),
            Span::styled(
                "[q / Ctrl+C]",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" Stop"),
        ]
    } else {
        vec![
            Span::styled(
                "[q / Ctrl+C]",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" Stop"),
        ]
    };
    let footer = Paragraph::new(Line::from(spans))
        .block(styled_block("Keys"))
        .wrap(Wrap { trim: true });
    frame.render_widget(footer, area);
}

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

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use time::OffsetDateTime;

    use super::*;

    fn sample_snapshot() -> TuiSnapshot {
        TuiSnapshot {
            version: "0.1.0",
            modes: vec![
                "send(2)".to_owned(),
                "drop".to_owned(),
                "proxy(1)".to_owned(),
            ],
            read_only: false,
            tls: true,
            active_iface: "en0 (192.168.1.42:49152)".to_owned(),
            nic_index: 0,
            nic_count: 2,
            can_cycle_nic: true,
            join_url: "https://192.168.1.42:49152/join?t=tok".to_owned(),
            mdns_url: Some("https://lanpipe-a4f2.local:49152".to_owned()),
            qr_lines: vec!["███ ███".to_owned(), "█ ███ █".to_owned()],
            no_qr: false,
            ttl_remaining: Some("14m 59s".to_owned()),
            peers: vec![PeerInfo {
                peer_id: "p_1234abcd".to_owned(),
                peer_label: "iPhone Safari".to_owned(),
                joined_at: OffsetDateTime::now_utc(),
            }],
            active_uploads: vec![ActiveUploadSnapshot {
                name: "video.mp4".to_owned(),
                committed_bytes: 50,
                total_bytes: 100,
            }],
            received_count: 3,
            shared_count: 2,
            scratchpad_count: 4,
            proxies: vec![
                ProxyStatus {
                    name: "web".to_owned(),
                    upstream_host: "127.0.0.1".to_owned(),
                    upstream_port: 5173,
                    lan_port: 49153,
                    online: true,
                },
                ProxyStatus {
                    name: "api".to_owned(),
                    upstream_host: "127.0.0.1".to_owned(),
                    upstream_port: 8080,
                    lan_port: 49154,
                    online: false,
                },
            ],
            recent_events: vec!["note +1 from iPhone Safari".to_owned()],
            show_no_conn_hint: false,
        }
    }

    fn buffer_text(backend: &TestBackend) -> String {
        let buf = backend.buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_wide_dashboard_with_all_sections() {
        let snap = sample_snapshot();
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_dashboard(f, &snap)).unwrap();
        let rendered = buffer_text(terminal.backend());

        assert!(rendered.contains("lanpipe v0.1.0"));
        assert!(rendered.contains("[TLS]"));
        assert!(rendered.contains("192.168.1.42:49152"));
        assert!(rendered.contains("lanpipe-a4f2.local"));
        assert!(rendered.contains("iPhone Safari"));
        assert!(rendered.contains("video.mp4  50% (50 B / 100 B)"));
        assert!(rendered.contains("[ONLINE]"));
        assert!(rendered.contains("[OFFLINE]"));
        assert!(rendered.contains("███ ███"));
        assert!(rendered.contains("[Tab] Switch NIC"));
    }

    #[test]
    fn narrow_viewport_replaces_oversized_qr_with_fallback_and_tiny_does_not_panic() {
        let mut snap = sample_snapshot();
        snap.qr_lines = vec!["▀▄".repeat(30); 12];

        let narrow_backend = TestBackend::new(60, 26);
        let mut narrow = Terminal::new(narrow_backend).unwrap();
        narrow.draw(|f| render_dashboard(f, &snap)).unwrap();
        let narrow_text = buffer_text(narrow.backend());
        assert!(narrow_text.contains("Expand terminal to display QR"));
        assert!(!narrow_text.contains("▀▄▀▄"));

        for (w, h) in [(40, 18), (20, 10)] {
            let tiny_backend = TestBackend::new(w, h);
            let mut tiny = Terminal::new(tiny_backend).unwrap();
            tiny.draw(|f| render_dashboard(f, &snap)).unwrap();
            let tiny_text = buffer_text(tiny.backend());
            assert!(!tiny_text.contains("▀▄▀▄"));
        }
    }

    #[test]
    fn sanitizes_escape_sequences_in_peer_and_upload_labels() {
        let mut snap = sample_snapshot();
        snap.peers[0].peer_label = "\x1b[31mFakePhone\x1b[0m".to_owned();
        snap.active_uploads[0].name = "bad\u{009b}2Jfile.bin".to_owned();

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_dashboard(f, &snap)).unwrap();
        let rendered = buffer_text(terminal.backend());
        assert!(!rendered.contains('\x1b'));
        assert!(!rendered.contains('\u{009b}'));
        assert!(rendered.contains("FakePhone"));
        assert!(rendered.contains("file.bin"));
    }

    #[test]
    fn recent_events_ring_caps_at_max_entries() {
        let mut ring = VecDeque::new();
        for i in 0..(MAX_RECENT_EVENTS + 10) {
            push_recent_event(&mut ring, format!("evt-{i}"));
        }
        assert_eq!(ring.len(), MAX_RECENT_EVENTS);
        assert_eq!(ring.front().map(String::as_str), Some("evt-10"));
    }

    #[test]
    fn renders_peer_overflow_indicator_when_more_than_four_peers_connected() {
        let mut snap = sample_snapshot();
        snap.peers = (1..=6)
            .map(|i| PeerInfo {
                peer_id: format!("p_0000000{i}"),
                peer_label: format!("Device {i}"),
                joined_at: OffsetDateTime::now_utc(),
            })
            .collect();

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_dashboard(f, &snap)).unwrap();
        let rendered = buffer_text(terminal.backend());
        assert!(rendered.contains("Peers (6)"));
        assert!(rendered.contains("Device 1"));
        assert!(rendered.contains("Device 3"));
        assert!(rendered.contains("… +3 more"));
        assert!(!rendered.contains("Device 4"));
    }
}
