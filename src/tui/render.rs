use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Gauge, List, ListItem, Paragraph, Wrap};

use super::snapshot::{TuiSnapshot, format_human_bytes};
use crate::net::diag::NO_CONNECTION_HINT;
use crate::net::tty::sanitize_terminal_label;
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

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use time::OffsetDateTime;

    use super::*;
    use crate::auth::PeerInfo;
    use crate::state::ProxyStatus;
    use crate::transfer::ActiveUploadSnapshot;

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
