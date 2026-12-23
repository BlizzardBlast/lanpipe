use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use bytesize::ByteSize;
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;
use thiserror::Error;
use time::OffsetDateTime;

/// Default maximum upload cap (100 GiB) when `--max-upload-size` is not set.
pub const DEFAULT_MAX_UPLOAD_CAP_BYTES: u64 = 100 * 1024 * 1024 * 1024;
/// Maximum scratchpad item size in bytes (64 KiB).
pub const MAX_SCRATCHPAD_ITEM_BYTES: usize = 64 * 1024;
/// Default idle timeout while awaiting the next body chunk on a streaming `tus` `PATCH`.
pub const DEFAULT_BODY_READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConflictPolicy {
    Rename,
    Overwrite,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxySpec {
    pub name: String,
    pub upstream_host: String,
    pub upstream_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub send: bool,
    pub drop: bool,
    pub pipe_out: bool,
    pub recv: bool,
    pub scratchpad: bool,
    pub proxy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrimaryTab {
    Recv,
    Pipe,
    Proxy,
    Files,
    Scratchpad,
}

impl Capabilities {
    #[must_use]
    pub fn primary_tab(&self) -> PrimaryTab {
        if self.recv {
            PrimaryTab::Recv
        } else if self.pipe_out && !self.send && !self.drop {
            PrimaryTab::Pipe
        } else if self.proxy && !self.send && !self.drop {
            PrimaryTab::Proxy
        } else if self.send || self.drop {
            PrimaryTab::Files
        } else {
            PrimaryTab::Scratchpad
        }
    }

    #[must_use]
    pub fn any_enabled(&self) -> bool {
        self.send || self.drop || self.pipe_out || self.recv || self.scratchpad || self.proxy
    }
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub send_paths: Vec<PathBuf>,
    pub drop_dir: Option<PathBuf>,
    pub proxies: Vec<ProxySpec>,
    pub allow_non_loopback_proxy: bool,
    pub capabilities: Capabilities,
    pub read_only: bool,
    pub ttl: Option<Duration>,
    pub expires_at: Option<OffsetDateTime>,
    pub idle: Option<Duration>,
    pub once: bool,
    pub on_conflict: ConflictPolicy,
    pub max_upload_bytes: u64,
    pub body_read_timeout: Duration,
    pub pipe_buffer_lines: usize,
    pub pipe_buffer_bytes: usize,
    pub bind_ip: IpAddr,
    pub port: u16,
    pub mdns: bool,
    pub tls: bool,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub no_qr: bool,
    pub tui: bool,
    pub quiet: bool,
    pub verbose: bool,
}

#[derive(Debug, Error)]
pub enum CliValidationError {
    #[error("{0}")]
    InvalidUsage(String),
}

#[derive(Debug, Parser)]
#[command(
    name = "lanpipe",
    version,
    about = "Zero-install, session-scoped LAN workspace for files, CLI pipes, scratchpad, and localhost previews"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Files or directories to share for download (Send mode)
    #[arg(value_name = "PATHS")]
    pub paths: Vec<PathBuf>,

    /// Enable uploads into target directory (created if missing)
    #[arg(short = 'd', long = "drop", value_name = "DIR")]
    pub drop: Option<PathBuf>,

    /// Reverse-proxy localhost:<PORT> (or HOST:PORT with opt-in) on an ephemeral LAN port (repeatable)
    #[arg(short = 'p', long = "proxy", value_name = "[NAME=][HOST:]PORT")]
    pub proxy: Vec<String>,

    /// Permit non-loopback upstream hosts in --proxy (disabled by default; SEC-5)
    #[arg(long = "allow-non-loopback-proxy")]
    pub allow_non_loopback_proxy: bool,

    /// Explicitly enable Scratchpad tab
    #[arg(long = "pad", conflicts_with = "no_pad")]
    pub pad: bool,

    /// Explicitly disable Scratchpad tab
    #[arg(long = "no-pad", conflicts_with = "pad")]
    pub no_pad: bool,

    /// Disallow all uploads, peer scratchpad writes, and recv
    #[arg(short = 'r', long = "read-only", global = true)]
    pub read_only: bool,

    /// Auto-shutdown after wall-clock duration (e.g., 15m, 2h)
    #[arg(long = "ttl", value_name = "DURATION", value_parser = parse_human_duration, global = true)]
    pub ttl: Option<Duration>,

    /// Auto-shutdown after inactivity duration (e.g., 10m)
    #[arg(long = "idle", value_name = "DURATION", value_parser = parse_human_duration, global = true)]
    pub idle: Option<Duration>,

    /// Auto-shutdown after first completed download or upload
    #[arg(long = "once")]
    pub once: bool,

    /// Upload filename conflict policy: rename | overwrite | reject
    #[arg(long = "on-conflict", value_enum, default_value_t = ConflictPolicy::Rename)]
    pub on_conflict: ConflictPolicy,

    /// Max total upload quota (e.g., 5GB, 500MB)
    #[arg(long = "max-upload-size", value_name = "SIZE")]
    pub max_upload_size: Option<ByteSize>,

    /// Max lines retained in Pipe Out ring buffer
    #[arg(long = "pipe-buffer-lines", value_name = "N", default_value_t = 5000)]
    pub pipe_buffer_lines: usize,

    /// Max MiB retained in Pipe Out ring buffer
    #[arg(long = "pipe-buffer-mb", value_name = "N", default_value_t = 10)]
    pub pipe_buffer_mb: usize,

    /// Specific IP address to bind (default: 0.0.0.0)
    #[arg(long = "bind", value_name = "IP", default_value_t = IpAddr::V4(Ipv4Addr::UNSPECIFIED), global = true)]
    pub bind: IpAddr,

    /// Workspace TCP port (default: 0 = ephemeral)
    #[arg(long = "port", value_name = "PORT", default_value_t = 0, global = true)]
    pub port: u16,

    /// Announce session on LAN via mDNS (.local)
    #[arg(long = "mdns", global = true)]
    pub mdns: bool,

    /// Enable HTTPS using an ephemeral self-signed cert (rustls)
    #[arg(long = "tls", global = true)]
    pub tls: bool,

    /// PEM certificate file (requires --tls-key)
    #[arg(
        long = "tls-cert",
        value_name = "PATH",
        requires = "tls_key",
        global = true
    )]
    pub tls_cert: Option<PathBuf>,

    /// PEM private key file (requires --tls-cert)
    #[arg(
        long = "tls-key",
        value_name = "PATH",
        requires = "tls_cert",
        global = true
    )]
    pub tls_key: Option<PathBuf>,

    /// Suppress terminal QR code rendering
    #[arg(long = "no-qr", global = true)]
    pub no_qr: bool,

    /// Launch interactive terminal dashboard (stderr/tty)
    #[arg(long = "tui")]
    pub tui: bool,

    /// Print only the join URL to stderr
    #[arg(short = 'q', long = "quiet", global = true)]
    pub quiet: bool,

    /// Enable debug tracing to stderr (never logs secrets)
    #[arg(short = 'v', long = "verbose", global = true)]
    pub verbose: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Receive a single file or text payload from a peer to stdout
    Recv,
}

impl Cli {
    pub fn resolve_config(
        self,
        stdin_is_terminal: bool,
    ) -> Result<SessionConfig, CliValidationError> {
        let is_recv = matches!(self.command, Some(Command::Recv));

        if self.read_only && self.drop.is_some() {
            return Err(CliValidationError::InvalidUsage(
                "--read-only cannot be combined with --drop".to_owned(),
            ));
        }

        if self.read_only && is_recv {
            return Err(CliValidationError::InvalidUsage(
                "--read-only cannot be combined with `recv` mode".to_owned(),
            ));
        }

        if self.tui && self.quiet {
            return Err(CliValidationError::InvalidUsage(
                "--tui cannot be combined with --quiet".to_owned(),
            ));
        }

        if is_recv && (!self.paths.is_empty() || self.drop.is_some() || !self.proxy.is_empty()) {
            return Err(CliValidationError::InvalidUsage(
                "`recv` mode cannot be combined with Send paths, --drop, or --proxy".to_owned(),
            ));
        }

        if self.pipe_buffer_lines == 0 {
            return Err(CliValidationError::InvalidUsage(
                "--pipe-buffer-lines must be greater than 0".to_owned(),
            ));
        }

        if self.pipe_buffer_mb == 0 {
            return Err(CliValidationError::InvalidUsage(
                "--pipe-buffer-mb must be greater than 0".to_owned(),
            ));
        }

        if let Some(ttl) = self.ttl
            && ttl.is_zero()
        {
            return Err(CliValidationError::InvalidUsage(
                "--ttl must be greater than 0".to_owned(),
            ));
        }

        if let Some(idle) = self.idle
            && idle.is_zero()
        {
            return Err(CliValidationError::InvalidUsage(
                "--idle must be greater than 0".to_owned(),
            ));
        }

        for path in &self.paths {
            if !path.exists() {
                return Err(CliValidationError::InvalidUsage(format!(
                    "shared path does not exist: {}",
                    path.display()
                )));
            }
        }

        if let Some(ref drop_dir) = self.drop
            && drop_dir.exists()
            && !drop_dir.is_dir()
        {
            return Err(CliValidationError::InvalidUsage(format!(
                "--drop path exists and is not a directory: {}",
                drop_dir.display()
            )));
        }

        let mut proxies = Vec::with_capacity(self.proxy.len());
        let mut seen_proxy_names = HashSet::new();
        for raw in &self.proxy {
            let spec = parse_proxy_spec(raw, self.allow_non_loopback_proxy)?;
            if !seen_proxy_names.insert(spec.name.clone()) {
                return Err(CliValidationError::InvalidUsage(format!(
                    "duplicate proxy name '{}'",
                    spec.name
                )));
            }
            proxies.push(spec);
        }

        let send = !self.paths.is_empty();
        let drop = self.drop.is_some();
        let pipe_out = !is_recv && !stdin_is_terminal;
        let proxy = !proxies.is_empty();
        let scratchpad = if self.no_pad || is_recv {
            false
        } else if self.pad {
            true
        } else {
            stdin_is_terminal
        };

        let capabilities = Capabilities {
            send,
            drop,
            pipe_out,
            recv: is_recv,
            scratchpad,
            proxy,
        };

        if !capabilities.any_enabled() {
            return Err(CliValidationError::InvalidUsage(
                "no workspace mode is active; provide paths, --drop, --proxy, piped stdin, or omit --no-pad"
                    .to_owned(),
            ));
        }

        let ttl = self.ttl;
        let expires_at = ttl.and_then(|dur| {
            time::Duration::try_from(dur)
                .ok()
                .map(|td| OffsetDateTime::now_utc() + td)
        });
        let idle = self.idle;

        let max_upload_bytes = compute_max_upload_bytes(
            self.max_upload_size.map(|s| s.as_u64()),
            self.drop.as_deref(),
        );

        let tls = self.tls || (self.tls_cert.is_some() && self.tls_key.is_some());

        Ok(SessionConfig {
            send_paths: self.paths,
            drop_dir: self.drop,
            proxies,
            allow_non_loopback_proxy: self.allow_non_loopback_proxy,
            capabilities,
            read_only: self.read_only,
            ttl,
            expires_at,
            idle,
            once: self.once,
            on_conflict: self.on_conflict,
            max_upload_bytes,
            body_read_timeout: DEFAULT_BODY_READ_TIMEOUT,
            pipe_buffer_lines: self.pipe_buffer_lines,
            pipe_buffer_bytes: self.pipe_buffer_mb.saturating_mul(1024 * 1024),
            bind_ip: self.bind,
            port: self.port,
            mdns: self.mdns,
            tls,
            tls_cert: self.tls_cert,
            tls_key: self.tls_key,
            no_qr: self.no_qr,
            tui: self.tui,
            quiet: self.quiet,
            verbose: self.verbose,
        })
    }
}

/// Parses human-friendly durations such as `150ms`, `30s`, `15m`, `2h`, `1d`, or `1h 30m 5s`.
pub fn parse_human_duration(raw: &str) -> Result<Duration, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("duration must not be empty".to_owned());
    }

    let mut total = Duration::ZERO;
    let mut rest = trimmed;
    let mut parsed_any = false;

    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }

        let digit_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digit_end == 0 {
            return Err(format!("invalid duration '{raw}': expected number"));
        }

        let value: u64 = rest[..digit_end]
            .parse()
            .map_err(|_| format!("invalid duration '{raw}': value overflows u64"))?;
        let after_digits = rest[digit_end..].trim_start();
        let unit_end = after_digits
            .find(|c: char| c.is_ascii_digit() || c.is_whitespace())
            .unwrap_or(after_digits.len());
        if unit_end == 0 {
            return Err(format!(
                "invalid duration '{raw}': missing unit (use ns, us, ms, s, m, h, or d)"
            ));
        }

        let unit_lower = after_digits[..unit_end].to_ascii_lowercase();
        let part = match unit_lower.as_str() {
            "ns" | "nsec" | "nsecs" => Duration::from_nanos(value),
            "us" | "µs" | "usec" | "usecs" => Duration::from_micros(value),
            "ms" | "msec" | "msecs" => Duration::from_millis(value),
            "s" | "sec" | "secs" | "second" | "seconds" => Duration::from_secs(value),
            "m" | "min" | "mins" | "minute" | "minutes" => value
                .checked_mul(60)
                .map(Duration::from_secs)
                .ok_or_else(|| format!("invalid duration '{raw}': overflow"))?,
            "h" | "hr" | "hrs" | "hour" | "hours" => value
                .checked_mul(3_600)
                .map(Duration::from_secs)
                .ok_or_else(|| format!("invalid duration '{raw}': overflow"))?,
            "d" | "day" | "days" => value
                .checked_mul(86_400)
                .map(Duration::from_secs)
                .ok_or_else(|| format!("invalid duration '{raw}': overflow"))?,
            other => {
                return Err(format!(
                    "invalid duration '{raw}': unknown unit '{other}' (use ns, us, ms, s, m, h, or d)"
                ));
            }
        };

        total = total
            .checked_add(part)
            .ok_or_else(|| format!("invalid duration '{raw}': overflow"))?;
        rest = &after_digits[unit_end..];
        parsed_any = true;
    }

    if !parsed_any {
        return Err("duration must not be empty".to_owned());
    }
    Ok(total)
}

pub fn parse_proxy_spec(
    raw: &str,
    allow_non_loopback: bool,
) -> Result<ProxySpec, CliValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliValidationError::InvalidUsage(
            "empty --proxy specification".to_owned(),
        ));
    }

    let (explicit_name, target) = match trimmed.split_once('=') {
        Some((name, rest)) => {
            let name = name.trim();
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(CliValidationError::InvalidUsage(format!(
                    "invalid proxy name '{name}': use ASCII alphanumeric, '-', or '_'"
                )));
            }
            (Some(name.to_owned()), rest.trim())
        }
        None => (None, trimmed),
    };

    let (upstream_host, port_str) = if let Some(stripped) = target.strip_prefix('[') {
        let Some((ipv6_host, after_bracket)) = stripped.split_once(']') else {
            return Err(CliValidationError::InvalidUsage(format!(
                "invalid IPv6 proxy target '{raw}'"
            )));
        };
        let Some(port_str) = after_bracket.strip_prefix(':') else {
            return Err(CliValidationError::InvalidUsage(format!(
                "missing port in IPv6 proxy target '{raw}'"
            )));
        };
        (ipv6_host.to_owned(), port_str)
    } else if let Some((host, port_str)) = target.rsplit_once(':') {
        if host.is_empty() {
            return Err(CliValidationError::InvalidUsage(format!(
                "empty host in proxy target '{raw}'"
            )));
        }
        (host.to_owned(), port_str)
    } else {
        ("127.0.0.1".to_owned(), target)
    };

    let upstream_port: u16 = port_str
        .parse()
        .map_err(|_| CliValidationError::InvalidUsage(format!("invalid proxy port in '{raw}'")))?;

    if upstream_port == 0 {
        return Err(CliValidationError::InvalidUsage(format!(
            "proxy port must be between 1 and 65535 in '{raw}'"
        )));
    }

    if !allow_non_loopback && !is_loopback_host(&upstream_host) {
        return Err(CliValidationError::InvalidUsage(format!(
            "non-loopback proxy target '{upstream_host}:{upstream_port}' requires --allow-non-loopback-proxy"
        )));
    }

    let name = explicit_name.unwrap_or_else(|| format!("port-{upstream_port}"));

    Ok(ProxySpec {
        name,
        upstream_host,
        upstream_port,
    })
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Pure upload quota calculation (`SEC-3`: `min(free_disk * 0.80, 100 GiB)` or explicit cap).
#[must_use]
pub fn compute_quota_from_available_bytes(
    explicit: Option<u64>,
    available_bytes: Option<u64>,
) -> u64 {
    if let Some(bytes) = explicit {
        return bytes;
    }
    let available = available_bytes.unwrap_or(DEFAULT_MAX_UPLOAD_CAP_BYTES);
    let eighty_percent = (available / 5).saturating_mul(4);
    eighty_percent.min(DEFAULT_MAX_UPLOAD_CAP_BYTES)
}

fn compute_max_upload_bytes(explicit: Option<u64>, drop_dir: Option<&std::path::Path>) -> u64 {
    if let Some(bytes) = explicit {
        return bytes;
    }
    let Some(dir) = drop_dir else {
        return 0;
    };

    // Walk up to the nearest existing directory to query available disk space.
    let mut probe = dir;
    while !probe.exists() {
        match probe.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => probe = parent,
            _ => {
                if dir.is_relative() {
                    probe = std::path::Path::new(".");
                }
                break;
            }
        }
    }

    let available = fs2::available_space(probe).ok();
    compute_quota_from_available_bytes(None, available)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_read_only_with_drop() {
        let cli = Cli::try_parse_from(["lanpipe", "--read-only", "--drop", "."]).unwrap();
        let err = cli.resolve_config(true).unwrap_err();
        assert!(err.to_string().contains("--read-only"));
    }

    #[test]
    fn rejects_read_only_with_recv() {
        let cli = Cli::try_parse_from(["lanpipe", "recv", "--read-only"]).unwrap();
        let err = cli.resolve_config(true).unwrap_err();
        assert!(err.to_string().contains("--read-only"));
    }

    #[test]
    fn rejects_non_loopback_proxy_without_opt_in() {
        let cli = Cli::try_parse_from(["lanpipe", "--proxy", "api=10.0.0.5:8080"]).unwrap();
        let err = cli.resolve_config(true).unwrap_err();
        assert!(err.to_string().contains("--allow-non-loopback-proxy"));

        let cli_ok = Cli::try_parse_from([
            "lanpipe",
            "--proxy",
            "api=10.0.0.5:8080",
            "--allow-non-loopback-proxy",
        ])
        .unwrap();
        let cfg = cli_ok.resolve_config(true).unwrap();
        assert_eq!(cfg.proxies.len(), 1);
        assert_eq!(cfg.proxies[0].name, "api");
        assert_eq!(cfg.proxies[0].upstream_host, "10.0.0.5");
        assert_eq!(cfg.proxies[0].upstream_port, 8080);
    }

    #[test]
    fn zero_arg_tty_is_scratchpad_only_no_pwd() {
        let cli = Cli::try_parse_from(["lanpipe"]).unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        assert!(!cfg.capabilities.send);
        assert!(cfg.send_paths.is_empty());
        assert!(cfg.capabilities.scratchpad);
        assert_eq!(cfg.capabilities.primary_tab(), PrimaryTab::Scratchpad);
    }

    #[test]
    fn pipe_out_primary_tab_and_composable_modes() {
        let cli = Cli::try_parse_from(["lanpipe"]).unwrap();
        let cfg = cli.resolve_config(false).unwrap();
        assert!(cfg.capabilities.pipe_out);
        assert!(!cfg.capabilities.scratchpad);
        assert_eq!(cfg.capabilities.primary_tab(), PrimaryTab::Pipe);

        let cli_proxy = Cli::try_parse_from(["lanpipe", "--proxy", "web=3000"]).unwrap();
        let cfg_proxy = cli_proxy.resolve_config(true).unwrap();
        assert!(cfg_proxy.capabilities.proxy);
        assert!(cfg_proxy.capabilities.scratchpad);
        assert_eq!(cfg_proxy.capabilities.primary_tab(), PrimaryTab::Proxy);
    }

    #[test]
    fn rejects_nonexistent_send_path() {
        let cli =
            Cli::try_parse_from(["lanpipe", "./definitely-does-not-exist-lanpipe-test"]).unwrap();
        let err = cli.resolve_config(true).unwrap_err();
        assert!(err.to_string().contains("does not exist"));
    }

    #[test]
    fn relative_nonexistent_drop_dir_probes_current_disk_quota() {
        let expected = compute_max_upload_bytes(None, Some(std::path::Path::new(".")));
        let relative =
            compute_max_upload_bytes(None, Some(std::path::Path::new("nonexistent_rel_drop_dir")));
        assert_eq!(relative, expected);
        assert!(relative > 0);
    }

    #[test]
    fn quota_calculation_applies_explicit_cap_eighty_percent_and_ceiling() {
        assert_eq!(
            compute_quota_from_available_bytes(Some(500_000_000), Some(1_000)),
            500_000_000
        );
        assert_eq!(compute_quota_from_available_bytes(None, Some(0)), 0);
        assert_eq!(
            compute_quota_from_available_bytes(None, Some(10 * 1024 * 1024 * 1024)),
            8 * 1024 * 1024 * 1024
        );
        assert_eq!(
            compute_quota_from_available_bytes(None, Some(500 * 1024 * 1024 * 1024)),
            DEFAULT_MAX_UPLOAD_CAP_BYTES
        );
    }

    #[test]
    fn rejects_drop_path_pointing_to_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir.txt");
        std::fs::write(&file, b"hello").unwrap();

        let cli = Cli::try_parse_from(["lanpipe", "--drop", file.to_str().unwrap()]).unwrap();
        let err = cli.resolve_config(true).unwrap_err();
        assert!(err.to_string().contains("not a directory"));
    }

    #[test]
    fn rejects_tui_with_quiet() {
        let cli = Cli::try_parse_from(["lanpipe", "--tui", "--quiet"]).unwrap();
        let err = cli.resolve_config(true).unwrap_err();
        assert!(
            err.to_string()
                .contains("--tui cannot be combined with --quiet")
        );
    }

    #[test]
    fn parses_human_durations_and_rejects_invalid_inputs() {
        assert_eq!(
            parse_human_duration("150ms").unwrap(),
            Duration::from_millis(150)
        );
        assert_eq!(
            parse_human_duration("30s").unwrap(),
            Duration::from_secs(30)
        );
        assert_eq!(
            parse_human_duration("15m").unwrap(),
            Duration::from_secs(15 * 60)
        );
        assert_eq!(
            parse_human_duration("2h").unwrap(),
            Duration::from_secs(2 * 3_600)
        );
        assert_eq!(
            parse_human_duration("1d").unwrap(),
            Duration::from_secs(86_400)
        );
        assert_eq!(
            parse_human_duration("1h30m").unwrap(),
            Duration::from_secs(5_400)
        );
        assert_eq!(
            parse_human_duration("1h 30m 5s").unwrap(),
            Duration::from_secs(5_405)
        );
        assert_eq!(
            parse_human_duration("500µs").unwrap(),
            Duration::from_micros(500)
        );
        assert_eq!(
            parse_human_duration("15M").unwrap(),
            Duration::from_secs(15 * 60)
        );
        assert_eq!(
            parse_human_duration("2H").unwrap(),
            Duration::from_secs(2 * 3_600)
        );
        assert_eq!(parse_human_duration("0s").unwrap(), Duration::ZERO);

        for bad in [
            "",
            "   ",
            "10",
            "abc",
            "10y",
            "99999999999999999999s",
            "999999999999999999d",
        ] {
            assert!(
                parse_human_duration(bad).is_err(),
                "expected error for duration {bad:?}"
            );
        }
    }
}
