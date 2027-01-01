use std::io::{self, Write};
use std::net::IpAddr;

use crate::cli::{Capabilities, SessionConfig};
use crate::net::interfaces::format_host_ip;

#[must_use]
pub fn build_join_url(tls: bool, ip: IpAddr, port: u16, token: &str) -> String {
    let scheme = if tls { "https" } else { "http" };
    let host = format_host_ip(ip);
    format!("{scheme}://{host}:{port}/join?t={token}")
}

pub fn render_qr_string(url: &str) -> Result<String, qr2term::QrError> {
    use qr2term::render::{QrDark, QrLight};

    const QUIET_ZONE: usize = 2;
    let mut matrix = qr2term::qr::Qr::from(url)?.to_matrix();
    matrix.surround(QUIET_ZONE, QrLight);
    let size = matrix.size();
    let pixels = matrix.pixels();

    // Use pure Unicode half-blocks with zero ANSI escapes so QR codes render identically
    // on TTYs, redirected/non-TTY panes, NO_COLOR consoles, and Ratatui (`--tui`).
    // On dark terminals, white glyphs ('█') form the light quiet zone and spaces (' ')
    // form the dark modules; on light terminals, cameras scan the inverted contrast cleanly.
    let rows = size.div_ceil(2);
    let mut out = String::with_capacity(rows * (size * 3 + 1));
    for row_pair in 0..rows {
        let top_row = row_pair * 2;
        let bottom_row = top_row + 1;
        for col in 0..size {
            let top = pixels.get(top_row * size + col).copied().unwrap_or(QrLight);
            let bottom = if bottom_row < size {
                pixels
                    .get(bottom_row * size + col)
                    .copied()
                    .unwrap_or(QrLight)
            } else {
                QrLight
            };
            let ch = match (top, bottom) {
                (QrLight, QrLight) => '█',
                (QrLight, QrDark) => '▀',
                (QrDark, QrLight) => '▄',
                (QrDark, QrDark) => ' ',
            };
            out.push(ch);
        }
        out.push('\n');
    }
    Ok(out)
}

/// Narrow display-only descriptor for rendering the host startup banner & QR code.
#[derive(Debug, Clone, Copy)]
pub struct StartupBannerInfo<'a> {
    pub capabilities: Capabilities,
    pub send_count: usize,
    pub proxy_count: usize,
    pub read_only: bool,
    pub tls: bool,
    pub no_qr: bool,
    pub quiet: bool,
    pub bind_is_unspecified: bool,
    pub interactive_tab_switch: bool,
    pub active_ip: IpAddr,
    pub active_iface_name: Option<&'a str>,
    pub port: u16,
    pub join_url: &'a str,
    pub mdns_host: Option<&'a str>,
    pub candidate_count: usize,
}

impl<'a> StartupBannerInfo<'a> {
    #[must_use]
    pub fn from_session(
        config: &SessionConfig,
        active_ip: IpAddr,
        active_iface_name: Option<&'a str>,
        port: u16,
        join_url: &'a str,
        candidate_count: usize,
    ) -> Self {
        Self {
            capabilities: config.capabilities,
            send_count: config.send_paths.len(),
            proxy_count: config.proxies.len(),
            read_only: config.read_only,
            tls: config.tls,
            no_qr: config.no_qr,
            quiet: config.quiet,
            bind_is_unspecified: config.bind_ip.is_unspecified(),
            interactive_tab_switch: config.bind_ip.is_unspecified() && candidate_count > 1,
            active_ip,
            active_iface_name,
            port,
            join_url,
            mdns_host: None,
            candidate_count,
        }
    }

    #[must_use]
    pub fn with_mdns_host(mut self, mdns_host: Option<&'a str>) -> Self {
        self.mdns_host = mdns_host;
        self
    }

    #[must_use]
    pub fn with_interactive_tab_switch(mut self, enabled: bool) -> Self {
        self.interactive_tab_switch =
            enabled && self.bind_is_unspecified && self.candidate_count > 1;
        self
    }
}

/// Returns display labels for all active session modes (`FR-1.1`), shared by the CLI banner
/// and the `--tui` dashboard header (`CR-P2-002`).
#[must_use]
pub fn format_mode_labels(
    capabilities: Capabilities,
    send_count: usize,
    proxy_count: usize,
) -> Vec<String> {
    let mut modes = Vec::new();
    if capabilities.send {
        modes.push(format!("send({send_count})"));
    }
    if capabilities.drop {
        modes.push("drop".to_owned());
    }
    if capabilities.pipe_out {
        modes.push("pipe".to_owned());
    }
    if capabilities.recv {
        modes.push("recv".to_owned());
    }
    if capabilities.scratchpad {
        modes.push("scratchpad".to_owned());
    }
    if capabilities.proxy {
        modes.push(format!("proxy({proxy_count})"));
    }
    modes
}

/// Write startup banner and optional UTF-8 QR code strictly to the provided writer (always `stderr`).
pub fn write_startup_banner<W: Write>(
    writer: &mut W,
    info: &StartupBannerInfo<'_>,
) -> io::Result<()> {
    if info.quiet {
        writeln!(writer, "{}", info.join_url)?;
        writer.flush()?;
        return Ok(());
    }

    let modes = format_mode_labels(info.capabilities, info.send_count, info.proxy_count);

    writeln!(writer)?;
    writeln!(
        writer,
        "lanpipe v{}  [{}]{}",
        env!("CARGO_PKG_VERSION"),
        modes.join(", "),
        if info.read_only { "  [READ-ONLY]" } else { "" }
    )?;

    let host = format_host_ip(info.active_ip);
    match info.active_iface_name {
        Some(name) => writeln!(
            writer,
            "Interface: {} ({host}:{})",
            crate::net::tty::sanitize_terminal_label(name),
            info.port
        )?,
        None => writeln!(writer, "Listening: {host}:{}", info.port)?,
    }

    if !info.tls {
        writeln!(
            writer,
            "Note: running over plain HTTP on LAN (use --tls for HTTPS on untrusted Wi-Fi)"
        )?;
    }

    writeln!(writer, "Join URL:  {}", info.join_url)?;
    if let Some(mdns_host) = info.mdns_host {
        let scheme = if info.tls { "https" } else { "http" };
        writeln!(writer, "mDNS Host: {scheme}://{mdns_host}:{}", info.port)?;
    }

    if !info.no_qr {
        match render_qr_string(info.join_url) {
            Ok(qr) => {
                writeln!(writer)?;
                write!(writer, "{qr}")?;
            }
            Err(err) => {
                writeln!(writer, "(QR rendering unavailable: {err})")?;
            }
        }
    }

    if info.candidate_count > 1 && info.bind_is_unspecified {
        if info.interactive_tab_switch {
            writeln!(
                writer,
                "Detected {} LAN interfaces. Press Tab to switch LAN interface, Ctrl+C to stop.",
                info.candidate_count
            )?;
        } else {
            writeln!(
                writer,
                "Detected {} LAN interfaces (use --bind <IP> to select another). Press Ctrl+C to stop.",
                info.candidate_count
            )?;
        }
    } else {
        writeln!(writer, "Press Ctrl+C to stop.")?;
    }

    writer.flush()
}

/// Renders an updated QR/connection banner strictly to `writer` (`stderr`) after interactive
/// `Tab` interface cycling (`FR-2.2`) without restarting listeners or dropping sessions.
pub fn write_nic_switch_banner<W: Write>(
    writer: &mut W,
    info: &StartupBannerInfo<'_>,
) -> io::Result<()> {
    writeln!(writer)?;
    writeln!(writer, "--- Switched LAN interface ---")?;

    let host = format_host_ip(info.active_ip);
    match info.active_iface_name {
        Some(name) => writeln!(
            writer,
            "Interface: {} ({host}:{})",
            crate::net::tty::sanitize_terminal_label(name),
            info.port
        )?,
        None => writeln!(writer, "Listening: {host}:{}", info.port)?,
    }
    writeln!(writer, "Join URL:  {}", info.join_url)?;
    if let Some(mdns_host) = info.mdns_host {
        let scheme = if info.tls { "https" } else { "http" };
        writeln!(writer, "mDNS Host: {scheme}://{mdns_host}:{}", info.port)?;
    }

    if !info.no_qr {
        match render_qr_string(info.join_url) {
            Ok(qr) => {
                writeln!(writer)?;
                write!(writer, "{qr}")?;
            }
            Err(err) => {
                writeln!(writer, "(QR rendering unavailable: {err})")?;
            }
        }
    }

    writeln!(
        writer,
        "Press Tab to switch LAN interface ({} available), Ctrl+C to stop.",
        info.candidate_count
    )?;
    writer.flush()
}

pub fn print_startup_banner_stderr(info: &StartupBannerInfo<'_>) -> io::Result<()> {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    write_startup_banner(&mut handle, info)
}

pub fn print_nic_switch_banner_stderr(info: &StartupBannerInfo<'_>) -> io::Result<()> {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    write_nic_switch_banner(&mut handle, info)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use clap::Parser;

    use super::*;
    use crate::cli::Cli;

    #[test]
    fn quiet_mode_writes_only_join_url() {
        let cli = Cli::try_parse_from(["lanpipe", "--quiet"]).unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
        let url = build_join_url(false, ip, 49152, "tok");
        let info = StartupBannerInfo::from_session(&cfg, ip, Some("en0"), 49152, &url, 1);

        let mut buf = Vec::new();
        write_startup_banner(&mut buf, &info).unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert_eq!(out, format!("{url}\n"));
    }

    #[test]
    fn default_mode_renders_qr_and_no_qr_suppresses_it() {
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
        let url = build_join_url(false, ip, 49152, "tok");

        let cli_qr = Cli::try_parse_from(["lanpipe"]).unwrap();
        let cfg_qr = cli_qr.resolve_config(true).unwrap();
        let info_qr = StartupBannerInfo::from_session(&cfg_qr, ip, Some("en0"), 49152, &url, 1);
        let mut with_qr = Vec::new();
        write_startup_banner(&mut with_qr, &info_qr).unwrap();

        let cli_no_qr = Cli::try_parse_from(["lanpipe", "--no-qr"]).unwrap();
        let cfg_no_qr = cli_no_qr.resolve_config(true).unwrap();
        let info_no_qr =
            StartupBannerInfo::from_session(&cfg_no_qr, ip, Some("en0"), 49152, &url, 1);
        let mut without_qr = Vec::new();
        write_startup_banner(&mut without_qr, &info_no_qr).unwrap();

        let s_with = String::from_utf8(with_qr).unwrap();
        let s_without = String::from_utf8(without_qr).unwrap();
        assert!(s_with.contains(&url));
        assert!(s_without.contains(&url));
        assert!(s_with.len() > s_without.len() + 200);
    }

    #[test]
    fn nic_switch_banner_renders_updated_interface_and_respects_no_qr() {
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 99));
        let url = build_join_url(false, ip, 49155, "tok");

        let cli_qr = Cli::try_parse_from(["lanpipe"]).unwrap();
        let cfg_qr = cli_qr.resolve_config(true).unwrap();
        let info_qr = StartupBannerInfo::from_session(&cfg_qr, ip, Some("eth0"), 49155, &url, 2)
            .with_mdns_host(Some("lanpipe-beef.local"));
        let mut with_qr = Vec::new();
        write_nic_switch_banner(&mut with_qr, &info_qr).unwrap();
        let text = String::from_utf8(with_qr).unwrap();
        assert!(text.contains("Switched LAN interface"));
        assert!(text.contains("eth0 (192.168.1.99:49155)"));
        assert!(text.contains(&url));
        assert!(text.contains("mDNS Host: http://lanpipe-beef.local:49155"));
        assert!(text.contains("Press Tab to switch LAN interface (2 available)"));

        let cli_no_qr = Cli::try_parse_from(["lanpipe", "--no-qr"]).unwrap();
        let cfg_no_qr = cli_no_qr.resolve_config(true).unwrap();
        let info_no_qr =
            StartupBannerInfo::from_session(&cfg_no_qr, ip, Some("eth0"), 49155, &url, 2);
        let mut without_qr = Vec::new();
        write_nic_switch_banner(&mut without_qr, &info_no_qr).unwrap();
        let text_no_qr = String::from_utf8(without_qr).unwrap();
        assert!(text_no_qr.contains(&url));
        assert!(text.len() > text_no_qr.len() + 200);
    }

    #[test]
    fn startup_banner_omits_tab_hint_when_non_interactive() {
        let cli = Cli::try_parse_from(["lanpipe", "--no-qr"]).unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
        let url = build_join_url(false, ip, 49152, "tok");

        let info_interactive =
            StartupBannerInfo::from_session(&cfg, ip, Some("en0"), 49152, &url, 2)
                .with_interactive_tab_switch(true);
        let mut buf_interactive = Vec::new();
        write_startup_banner(&mut buf_interactive, &info_interactive).unwrap();
        let text_interactive = String::from_utf8(buf_interactive).unwrap();
        assert!(text_interactive.contains("Press Tab to switch LAN interface"));

        let info_non_interactive =
            StartupBannerInfo::from_session(&cfg, ip, Some("en0"), 49152, &url, 2)
                .with_interactive_tab_switch(false);
        let mut buf_non_interactive = Vec::new();
        write_startup_banner(&mut buf_non_interactive, &info_non_interactive).unwrap();
        let text_non_interactive = String::from_utf8(buf_non_interactive).unwrap();
        assert!(!text_non_interactive.contains("Press Tab"));
        assert!(text_non_interactive.contains("--bind <IP>"));
    }

    #[test]
    fn render_qr_string_uses_pure_unicode_half_blocks_with_quiet_zone() {
        let qr = render_qr_string("http://192.168.18.9:59779/join?t=testtoken123456").unwrap();
        assert!(
            !qr.contains('\x1b'),
            "QR must not contain ANSI escape codes"
        );
        assert!(qr.contains('█'));
        assert!(qr.contains('▀'));
        assert!(qr.contains('▄'));
        assert!(qr.contains(' '));

        let lines: Vec<&str> = qr.lines().collect();
        assert!(!lines.is_empty());
        let expected_width = lines[0].chars().count();
        assert!(expected_width >= 25);
        assert!(
            lines.iter().all(|l| l.chars().count() == expected_width),
            "every QR row must have identical character width"
        );
        assert!(
            lines[0].chars().all(|c| c == '█'),
            "top quiet-zone border must be solid '█'"
        );
        assert!(
            lines[lines.len() - 1].chars().all(|c| c == '█'),
            "bottom quiet-zone border must be solid '█'"
        );
    }
}
