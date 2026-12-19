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
    qr2term::generate_qr_string(url)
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

    let mut modes = Vec::new();
    if info.capabilities.send {
        modes.push(format!("send({})", info.send_count));
    }
    if info.capabilities.drop {
        modes.push("drop".to_owned());
    }
    if info.capabilities.pipe_out {
        modes.push("pipe".to_owned());
    }
    if info.capabilities.recv {
        modes.push("recv".to_owned());
    }
    if info.capabilities.scratchpad {
        modes.push("scratchpad".to_owned());
    }
    if info.capabilities.proxy {
        modes.push(format!("proxy({})", info.proxy_count));
    }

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
        Some(name) => writeln!(writer, "Interface: {name} ({host}:{})", info.port)?,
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
        writeln!(
            writer,
            "Detected {} LAN interfaces. Press Ctrl+C to stop.",
            info.candidate_count
        )?;
    } else {
        writeln!(writer, "Press Ctrl+C to stop.")?;
    }

    writer.flush()
}

pub fn print_startup_banner_stderr(info: &StartupBannerInfo<'_>) -> io::Result<()> {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    write_startup_banner(&mut handle, info)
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
}
