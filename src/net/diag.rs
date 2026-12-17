use std::io::{self, Write};
use std::time::Duration;

use crate::auth::AuthService;
use crate::lifecycle::LifecycleCoordinator;
use crate::net::interfaces::InterfaceCandidate;

pub const NO_CONNECTION_HINT_DELAY: Duration = Duration::from_secs(20);

pub const WSL2_NAT_WARNING: &str = "Warning: WSL2 NAT networking detected (only private 172.16-31.x address found).\n\
Hint: Enable `networkingMode=mirrored` in ~/.wslconfig or forward the port with Windows `netsh interface portproxy` so LAN devices can connect.";

pub const NO_CONNECTION_HINT: &str = "Hint: No device has connected yet. Check your OS firewall rules (allow lanpipe on Private/LAN networks) and ensure your Wi-Fi router does not have AP/client isolation enabled.";

pub fn is_wsl2_nat(proc_version: &str, candidates: &[InterfaceCandidate]) -> bool {
    let lower = proc_version.to_ascii_lowercase();
    if !(lower.contains("microsoft") || lower.contains("wsl2")) {
        return false;
    }

    if candidates.is_empty() {
        return false;
    }

    let has_non_172_private = candidates.iter().any(|c| {
        let [a, _, _, _] = c.ip.octets();
        a == 192 || a == 10
    });
    if has_non_172_private {
        return false;
    }

    candidates.iter().all(|c| {
        let [a, b, _, _] = c.ip.octets();
        a == 172 && (16..=31).contains(&b)
    })
}

pub fn emit_wsl2_warning_if_needed<W: Write>(
    writer: &mut W,
    proc_version: Option<&str>,
    candidates: &[InterfaceCandidate],
    quiet: bool,
) -> io::Result<bool> {
    if quiet {
        return Ok(false);
    }
    let Some(version) = proc_version else {
        return Ok(false);
    };
    if is_wsl2_nat(version, candidates) {
        writeln!(writer, "{WSL2_NAT_WARNING}")?;
        writer.flush()?;
        return Ok(true);
    }
    Ok(false)
}

pub async fn check_wsl2_warning_stderr(candidates: &[InterfaceCandidate], quiet: bool) {
    if quiet {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let proc_version = tokio::fs::read_to_string("/proc/version").await.ok();
        let stderr = io::stderr();
        let mut handle = stderr.lock();
        let _ =
            emit_wsl2_warning_if_needed(&mut handle, proc_version.as_deref(), candidates, quiet);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = candidates;
    }
}

pub fn spawn_no_connection_watchdog(
    auth: AuthService,
    lifecycle: LifecycleCoordinator,
    quiet: bool,
) {
    if quiet {
        return;
    }

    let cancel = lifecycle.cancel_token();
    lifecycle.tracker().spawn(async move {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(NO_CONNECTION_HINT_DELAY) => {
                if !auth.has_any_peer_connected() {
                    let stderr = io::stderr();
                    let mut handle = stderr.lock();
                    let _ = writeln!(handle, "\n{NO_CONNECTION_HINT}");
                    let _ = handle.flush();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn detects_wsl2_nat_and_emits_warning_to_writer() {
        let wsl_proc = "Linux version 5.15.153.1-microsoft-standard-WSL2 (root@build)";
        let nat_candidates = vec![InterfaceCandidate {
            name: "eth0".to_owned(),
            ip: Ipv4Addr::new(172, 24, 130, 12),
            is_p2p: false,
            score: 165,
        }];
        assert!(is_wsl2_nat(wsl_proc, &nat_candidates));

        let mut buf = Vec::new();
        let emitted =
            emit_wsl2_warning_if_needed(&mut buf, Some(wsl_proc), &nat_candidates, false).unwrap();
        assert!(emitted);
        let msg = String::from_utf8(buf).unwrap();
        assert!(msg.contains("networkingMode=mirrored"));

        // Suppressed when quiet
        let mut quiet_buf = Vec::new();
        let emitted_quiet =
            emit_wsl2_warning_if_needed(&mut quiet_buf, Some(wsl_proc), &nat_candidates, true)
                .unwrap();
        assert!(!emitted_quiet);
        assert!(quiet_buf.is_empty());
    }

    #[test]
    fn does_not_warn_on_mirrored_wsl2_or_native_linux() {
        let wsl_proc = "Linux version 5.15.153.1-microsoft-standard-WSL2";
        let mirrored_candidates = vec![InterfaceCandidate {
            name: "eth0".to_owned(),
            ip: Ipv4Addr::new(192, 168, 1, 50),
            is_p2p: false,
            score: 165,
        }];
        assert!(!is_wsl2_nat(wsl_proc, &mirrored_candidates));

        let native_proc = "Linux version 6.8.0-generic (ubuntu)";
        let nat_candidates = vec![InterfaceCandidate {
            name: "eth0".to_owned(),
            ip: Ipv4Addr::new(172, 24, 130, 12),
            is_p2p: false,
            score: 165,
        }];
        assert!(!is_wsl2_nat(native_proc, &nat_candidates));
    }
}
