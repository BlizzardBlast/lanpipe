use std::time::Duration;

use crate::auth::AuthService;
use crate::lifecycle::LifecycleCoordinator;
use crate::net::interfaces::InterfaceCandidate;
use crate::net::tty::write_stderr_line;

pub const NO_CONNECTION_HINT_DELAY: Duration = Duration::from_secs(20);

pub const WSL2_NAT_WARNING: &str = "Warning: WSL2 NAT networking detected (only private 172.16-31.x address found).\n\
Hint: Enable `networkingMode=mirrored` in ~/.wslconfig or forward the port with Windows `netsh interface portproxy` so LAN devices can connect.";

pub const NO_CONNECTION_HINT: &str = "Hint: No device has connected yet. Check your OS firewall rules (allow lanpipe on Private/LAN networks) and ensure your Wi-Fi router does not have AP/client isolation enabled.";

pub fn is_wsl2_nat(proc_version: &str, candidates: &[InterfaceCandidate]) -> bool {
    let lower = proc_version.to_ascii_lowercase();
    if !(lower.contains("microsoft") || lower.contains("wsl2")) {
        return false;
    }

    let lan_candidates: Vec<&InterfaceCandidate> = candidates
        .iter()
        .filter(|c| c.score > 0 && !c.is_p2p)
        .collect();
    if lan_candidates.is_empty() {
        return false;
    }

    lan_candidates.iter().all(|c| {
        let [a, b, _, _] = c.ip.octets();
        a == 172 && (16..=31).contains(&b)
    })
}

pub async fn detect_wsl2_nat(candidates: &[InterfaceCandidate]) -> bool {
    #[cfg(target_os = "linux")]
    {
        match tokio::fs::read_to_string("/proc/version").await {
            Ok(version) => is_wsl2_nat(&version, candidates),
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = candidates;
        false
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
                    write_stderr_line(&format!("\n{NO_CONNECTION_HINT}"));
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
    fn detects_wsl2_nat() {
        let wsl_proc = "Linux version 5.15.153.1-microsoft-standard-WSL2 (root@build)";
        let nat_candidates = vec![InterfaceCandidate {
            name: "eth0".to_owned(),
            ip: Ipv4Addr::new(172, 24, 130, 12),
            is_p2p: false,
            score: 165,
        }];
        assert!(is_wsl2_nat(wsl_proc, &nat_candidates));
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
