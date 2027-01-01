use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use time::OffsetDateTime;

use crate::auth::PeerInfo;
use crate::net::diag::NO_CONNECTION_HINT_DELAY;
use crate::net::interfaces::format_host_ip;
use crate::net::qr::{build_join_url, format_mode_labels, render_qr_string};
use crate::net::tty::sanitize_terminal_label;
use crate::scratchpad::ScratchpadStore;
use crate::state::{AppState, ProxyStatus, ServerEvent};
use crate::transfer::ActiveUploadSnapshot;

pub const MAX_RECENT_EVENTS: usize = 20;

/// Cached rendered QR payload keyed by join URL: `(join_url, lines, error)`.
pub type CachedQr = (String, Arc<[String]>, Option<String>);

/// Pure read-only snapshot rendered by [`super::render_dashboard`].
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
    pub qr_lines: Arc<[String]>,
    pub qr_error: Option<String>,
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
    pub show_wsl2_warning: bool,
}

impl TuiSnapshot {
    #[must_use]
    pub fn capture(
        state: &AppState,
        workspace_port: u16,
        mdns_host: Option<&str>,
        recent_events: &VecDeque<String>,
        elapsed: Duration,
        cached_qr: &mut Option<CachedQr>,
        show_wsl2_warning: bool,
    ) -> Self {
        let caps = state.config.capabilities;
        let modes = format_mode_labels(
            caps,
            state.config.send_paths.len(),
            state.config.proxies.len(),
        );

        let (active_ip, _, nic_index) = state.network.active_snapshot();
        let host = format_host_ip(active_ip);
        let fallback_label = if active_ip.is_loopback() && state.config.bind_ip.is_unspecified() {
            "loopback"
        } else {
            "bind"
        };
        let iface_name =
            sanitize_terminal_label(state.network.active_iface_name().unwrap_or(fallback_label));
        let active_iface = format!("{iface_name} ({host}:{workspace_port})");
        let nic_count = state.network.candidate_count();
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

        let (qr_lines, qr_error): (Arc<[String]>, Option<String>) = if state.config.no_qr {
            (Arc::from([]), None)
        } else {
            let matches_cache = cached_qr
                .as_ref()
                .is_some_and(|(cached_url, _, _)| cached_url == &join_url);
            if !matches_cache {
                let (rendered, err_msg): (Arc<[String]>, Option<String>) =
                    match render_qr_string(&join_url) {
                        Ok(raw) => (
                            raw.lines().map(str::to_owned).collect::<Vec<_>>().into(),
                            None,
                        ),
                        Err(err) => (Arc::from([]), Some(format!("QR unavailable: {err}"))),
                    };
                *cached_qr = Some((join_url.clone(), rendered, err_msg));
            }
            cached_qr
                .as_ref()
                .map(|(_, lines, err)| (Arc::clone(lines), err.clone()))
                .unwrap_or_else(|| (Arc::from([]), None))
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
        let shared_count = state.resources.len();
        let scratchpad_count = state.scratchpad.as_ref().map_or(0, ScratchpadStore::len);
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
            qr_error,
            no_qr: state.config.no_qr,
            ttl_remaining,
            peers,
            active_uploads,
            received_count,
            shared_count,
            scratchpad_count,
            proxies,
            recent_events: recent_events.iter().cloned().collect(),
            show_no_conn_hint,
            show_wsl2_warning,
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

pub(super) fn format_server_event(event: &ServerEvent) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_events_ring_caps_at_max_entries() {
        let mut ring = VecDeque::new();
        for i in 0..(MAX_RECENT_EVENTS + 10) {
            push_recent_event(&mut ring, format!("evt-{i}"));
        }
        assert_eq!(ring.len(), MAX_RECENT_EVENTS);
        assert_eq!(ring.front().map(String::as_str), Some("evt-10"));
    }
}
