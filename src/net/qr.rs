use std::io::{self, Write};
use std::net::IpAddr;

use crate::cli::SessionConfig;
use crate::net::interfaces::format_host_ip;

pub fn build_join_url(tls: bool, ip: IpAddr, port: u16, token: &str) -> String {
    let scheme = if tls { "https" } else { "http" };
    let host = format_host_ip(ip);
    format!("{scheme}://{host}:{port}/join?t={token}")
}

pub fn render_qr_string(url: &str) -> Result<String, qr2term::QrError> {
    qr2term::generate_qr_string(url)
}

/// Write startup banner and optional UTF-8 QR code strictly to the provided writer (always `stderr`).
pub fn write_startup_banner<W: Write>(
    writer: &mut W,
    config: &SessionConfig,
    active_ip: IpAddr,
    active_iface_name: Option<&str>,
    port: u16,
    join_url: &str,
    candidate_count: usize,
) -> io::Result<()> {
    if config.quiet {
        writeln!(writer, "{join_url}")?;
        writer.flush()?;
        return Ok(());
    }

    let mut modes = Vec::new();
    if config.capabilities.send {
        modes.push(format!("send({})", config.send_paths.len()));
    }
    if config.capabilities.drop {
        modes.push("drop".to_owned());
    }
    if config.capabilities.pipe_out {
        modes.push("pipe".to_owned());
    }
    if config.capabilities.recv {
        modes.push("recv".to_owned());
    }
    if config.capabilities.scratchpad {
        modes.push("scratchpad".to_owned());
    }
    if config.capabilities.proxy {
        modes.push(format!("proxy({})", config.proxies.len()));
    }

    writeln!(writer)?;
    writeln!(
        writer,
        "lanpipe v{}  [{}]{}",
        env!("CARGO_PKG_VERSION"),
        modes.join(", "),
        if config.read_only {
            "  [READ-ONLY]"
        } else {
            ""
        }
    )?;

    let host = format_host_ip(active_ip);
    match active_iface_name {
        Some(name) => writeln!(writer, "Interface: {name} ({host}:{port})")?,
        None => writeln!(writer, "Listening: {host}:{port}")?,
    }

    if !config.tls {
        writeln!(
            writer,
            "Note: running over plain HTTP on LAN (use --tls for HTTPS on untrusted Wi-Fi)"
        )?;
    }

    writeln!(writer, "Join URL:  {join_url}")?;

    if !config.no_qr {
        match render_qr_string(join_url) {
            Ok(qr) => {
                writeln!(writer)?;
                write!(writer, "{qr}")?;
            }
            Err(err) => {
                writeln!(writer, "(QR rendering unavailable: {err})")?;
            }
        }
    }

    if candidate_count > 1 && config.bind_ip.is_unspecified() {
        writeln!(
            writer,
            "Detected {candidate_count} LAN interfaces. Press Ctrl+C to stop."
        )?;
    } else {
        writeln!(writer, "Press Ctrl+C to stop.")?;
    }

    writer.flush()
}

pub fn print_startup_banner_stderr(
    config: &SessionConfig,
    active_ip: IpAddr,
    active_iface_name: Option<&str>,
    port: u16,
    join_url: &str,
    candidate_count: usize,
) -> io::Result<()> {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    write_startup_banner(
        &mut handle,
        config,
        active_ip,
        active_iface_name,
        port,
        join_url,
        candidate_count,
    )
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
        let url = build_join_url(
            false,
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
            49152,
            "tok",
        );
        let mut buf = Vec::new();
        write_startup_banner(
            &mut buf,
            &cfg,
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
            Some("en0"),
            49152,
            &url,
            1,
        )
        .unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert_eq!(out, format!("{url}\n"));
    }

    #[test]
    fn default_mode_renders_qr_and_no_qr_suppresses_it() {
        let url = build_join_url(
            false,
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
            49152,
            "tok",
        );

        let cli_qr = Cli::try_parse_from(["lanpipe"]).unwrap();
        let cfg_qr = cli_qr.resolve_config(true).unwrap();
        let mut with_qr = Vec::new();
        write_startup_banner(
            &mut with_qr,
            &cfg_qr,
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
            Some("en0"),
            49152,
            &url,
            1,
        )
        .unwrap();

        let cli_no_qr = Cli::try_parse_from(["lanpipe", "--no-qr"]).unwrap();
        let cfg_no_qr = cli_no_qr.resolve_config(true).unwrap();
        let mut without_qr = Vec::new();
        write_startup_banner(
            &mut without_qr,
            &cfg_no_qr,
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
            Some("en0"),
            49152,
            &url,
            1,
        )
        .unwrap();

        let s_with = String::from_utf8(with_qr).unwrap();
        let s_without = String::from_utf8(without_qr).unwrap();
        assert!(s_with.contains(&url));
        assert!(s_without.contains(&url));
        assert!(s_with.len() > s_without.len() + 200);
    }
}
