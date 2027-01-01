use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use if_addrs::IfOperStatus;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawInterface {
    pub name: String,
    pub ip: IpAddr,
    pub is_loopback: bool,
    pub is_p2p: bool,
    pub is_up: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceCandidate {
    pub name: String,
    pub ip: Ipv4Addr,
    pub is_p2p: bool,
    pub score: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ipv6Candidate {
    pub name: String,
    pub ip: Ipv6Addr,
    pub is_p2p: bool,
    pub score: i32,
}

#[derive(Debug)]
pub struct NetworkState {
    candidates: Vec<InterfaceCandidate>,
    dual_stack_ipv4: Vec<InterfaceCandidate>,
    ipv6_candidates: Vec<Ipv6Addr>,
    ipv6_named: Vec<Ipv6Candidate>,
    selected_idx: AtomicUsize,
    explicit_bind: Option<IpAddr>,
    allowed_hosts: Vec<String>,
}

impl NetworkState {
    pub fn discover(bind_ip: IpAddr) -> Self {
        if !bind_ip.is_unspecified() {
            let candidates = match bind_ip {
                IpAddr::V4(v4) => vec![InterfaceCandidate {
                    name: "bind".to_owned(),
                    ip: v4,
                    is_p2p: false,
                    score: 1000,
                }],
                IpAddr::V6(_) => Vec::new(),
            };
            let allowed_hosts = compute_allowed_hosts(Some(bind_ip), &candidates, &[]);
            return Self {
                candidates,
                dual_stack_ipv4: Vec::new(),
                ipv6_candidates: Vec::new(),
                ipv6_named: Vec::new(),
                selected_idx: AtomicUsize::new(0),
                explicit_bind: Some(bind_ip),
                allowed_hosts,
            };
        }

        let raw = collect_os_interfaces();
        if bind_ip.is_ipv6() {
            let default_v6 = probe_default_route_ipv6();
            let ipv6_named = rank_ipv6_interfaces(&raw, default_v6);
            let ipv6_candidates: Vec<Ipv6Addr> = ipv6_named.iter().map(|c| c.ip).collect();
            let dual_stack_ipv4 = if cfg!(unix) {
                rank_interfaces(&raw, probe_default_route_ipv4())
            } else {
                Vec::new()
            };
            let allowed_hosts =
                compute_allowed_hosts(Some(bind_ip), &dual_stack_ipv4, &ipv6_candidates);
            let fallback = if ipv6_candidates.is_empty() {
                dual_stack_ipv4
                    .first()
                    .map(|c| IpAddr::V4(c.ip))
                    .or(Some(IpAddr::V6(Ipv6Addr::LOCALHOST)))
            } else {
                None
            };
            return Self {
                candidates: Vec::new(),
                dual_stack_ipv4,
                ipv6_candidates,
                ipv6_named,
                selected_idx: AtomicUsize::new(0),
                explicit_bind: fallback,
                allowed_hosts,
            };
        }

        let default_route_ip = probe_default_route_ipv4();
        let candidates = rank_interfaces(&raw, default_route_ip);
        let allowed_hosts = compute_allowed_hosts(None, &candidates, &[]);

        Self {
            candidates,
            dual_stack_ipv4: Vec::new(),
            ipv6_candidates: Vec::new(),
            ipv6_named: Vec::new(),
            selected_idx: AtomicUsize::new(0),
            explicit_bind: None,
            allowed_hosts,
        }
    }

    pub fn from_candidates(candidates: Vec<InterfaceCandidate>) -> Self {
        let allowed_hosts = compute_allowed_hosts(None, &candidates, &[]);
        Self {
            candidates,
            dual_stack_ipv4: Vec::new(),
            ipv6_candidates: Vec::new(),
            ipv6_named: Vec::new(),
            selected_idx: AtomicUsize::new(0),
            explicit_bind: None,
            allowed_hosts,
        }
    }

    pub fn candidates(&self) -> &[InterfaceCandidate] {
        &self.candidates
    }

    /// Reachable IPv4 candidates (primary in IPv4 mode, dual-stack IPv4 in Unix `--bind ::` mode).
    #[must_use]
    pub fn ipv4_candidates(&self) -> &[InterfaceCandidate] {
        if !self.candidates.is_empty() {
            &self.candidates
        } else {
            &self.dual_stack_ipv4
        }
    }

    #[must_use]
    pub fn ipv6_candidates(&self) -> &[Ipv6Addr] {
        &self.ipv6_candidates
    }

    #[must_use]
    pub fn ipv6_named_candidates(&self) -> &[Ipv6Candidate] {
        &self.ipv6_named
    }

    /// All reachable bound IPs for TLS Subject Alternative Names (`--bind ::` includes dual-stack IPv4).
    #[must_use]
    pub fn tls_san_ips(&self) -> Vec<IpAddr> {
        let mut ips = Vec::new();
        for c in &self.candidates {
            let ip = IpAddr::V4(c.ip);
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        for c in &self.dual_stack_ipv4 {
            let ip = IpAddr::V4(c.ip);
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        for v6 in &self.ipv6_candidates {
            let ip = IpAddr::V6(*v6);
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
        let active = self.active_ip();
        if !ips.contains(&active) {
            ips.push(active);
        }
        ips
    }

    #[must_use]
    pub fn candidate_count(&self) -> usize {
        if !self.ipv6_candidates.is_empty() {
            self.ipv6_candidates.len()
        } else {
            self.candidates.len()
        }
    }

    #[must_use]
    pub fn active_iface_name(&self) -> Option<&str> {
        if let Some(ip) = self.explicit_bind {
            if let Some(c) = self.candidates.first() {
                return Some(c.name.as_str());
            }
            if let IpAddr::V4(v4) = ip
                && let Some(c) = self.dual_stack_ipv4.iter().find(|c| c.ip == v4)
            {
                return Some(c.name.as_str());
            }
            return None;
        }
        if !self.ipv6_named.is_empty() {
            let idx = self.selected_idx.load(AtomicOrdering::Acquire);
            let effective_idx = if idx < self.ipv6_named.len() { idx } else { 0 };
            return Some(self.ipv6_named[effective_idx].name.as_str());
        }
        self.active_candidate().map(|c| c.name.as_str())
    }

    #[must_use]
    pub fn active_snapshot(&self) -> (IpAddr, Option<&InterfaceCandidate>, usize) {
        if let Some(ip) = self.explicit_bind {
            return (ip, self.candidates.first(), 0);
        }
        if !self.ipv6_candidates.is_empty() {
            let idx = self.selected_idx.load(AtomicOrdering::Acquire);
            let effective_idx = if idx < self.ipv6_candidates.len() {
                idx
            } else {
                0
            };
            return (
                IpAddr::V6(self.ipv6_candidates[effective_idx]),
                None,
                effective_idx,
            );
        }
        let idx = self.selected_idx.load(AtomicOrdering::Acquire);
        let candidate = self.candidates.get(idx).or_else(|| self.candidates.first());
        let ip = candidate
            .map(|c| IpAddr::V4(c.ip))
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let effective_idx = if self.candidates.get(idx).is_some() {
            idx
        } else {
            0
        };
        (ip, candidate, effective_idx)
    }

    #[must_use]
    pub fn active_ip(&self) -> IpAddr {
        self.active_snapshot().0
    }

    #[must_use]
    pub fn active_candidate(&self) -> Option<&InterfaceCandidate> {
        self.active_snapshot().1
    }

    fn advance_index(&self) -> Option<usize> {
        let len = self.candidate_count();
        if len == 0 || self.explicit_bind.is_some() {
            return None;
        }
        let mut current = self.selected_idx.load(AtomicOrdering::Acquire);
        loop {
            let next = (current + 1) % len;
            match self.selected_idx.compare_exchange_weak(
                current,
                next,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            ) {
                Ok(_) => return Some(next),
                Err(observed) => current = observed,
            }
        }
    }

    pub fn cycle_next(&self) -> Option<&InterfaceCandidate> {
        let Some(next) = self.advance_index() else {
            return self.active_candidate();
        };
        self.candidates.get(next)
    }

    pub fn cycle_next_ip(&self) -> Option<IpAddr> {
        let next = self.advance_index()?;
        if !self.ipv6_candidates.is_empty() {
            return self.ipv6_candidates.get(next).copied().map(IpAddr::V6);
        }
        self.candidates.get(next).map(|c| IpAddr::V4(c.ip))
    }

    #[must_use]
    pub fn allowed_hosts(&self) -> &[String] {
        &self.allowed_hosts
    }
}

/// Probe OS default outbound IPv6 address via a non-transmitting UDP connect.
pub fn probe_default_route_ipv6() -> Option<Ipv6Addr> {
    let socket = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).ok()?;
    let target = std::net::SocketAddrV6::new(
        Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111),
        80,
        0,
        0,
    );
    socket.connect(target).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V6(ip)
            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_unicast_link_local() =>
        {
            Some(ip)
        }
        _ => None,
    }
}

fn rank_ipv6_interfaces(
    raw: &[RawInterface],
    default_route_ip: Option<Ipv6Addr>,
) -> Vec<Ipv6Candidate> {
    let mut scored: Vec<Ipv6Candidate> = raw
        .iter()
        .filter_map(|iface| {
            if !iface.is_up || iface.is_loopback {
                return None;
            }
            let IpAddr::V6(v6) = iface.ip else {
                return None;
            };
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local()
                || v6.to_ipv4_mapped().is_some()
            {
                return None;
            }
            let score = score_ipv6_interface(&iface.name, v6, iface.is_p2p, default_route_ip);
            Some(Ipv6Candidate {
                name: iface.name.clone(),
                ip: v6,
                is_p2p: iface.is_p2p,
                score,
            })
        })
        .collect();

    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.ip.cmp(&b.ip))
    });

    let mut deduped: Vec<Ipv6Candidate> = Vec::with_capacity(scored.len());
    for candidate in scored {
        if !deduped.iter().any(|c| c.ip == candidate.ip) {
            deduped.push(candidate);
        }
    }
    deduped
}

fn score_ipv6_interface(
    name: &str,
    ip: Ipv6Addr,
    is_p2p: bool,
    default_route_ip: Option<Ipv6Addr>,
) -> i32 {
    let lower = name.to_ascii_lowercase();
    let is_virtual = is_virtual_or_tunnel_name_lower(&lower);
    let mut score = 0;

    // Prefer ULA (fc00::/7) slightly over global routable on LAN, matching RFC1918 bias.
    let seg0 = ip.segments()[0];
    if (seg0 & 0xfe00) == 0xfc00 {
        score += 100;
    } else {
        score += 80;
    }

    if is_physical_name_lower(&lower) && !is_virtual {
        score += 40;
    }

    if default_route_ip == Some(ip) {
        score += 25;
    }

    if is_p2p || is_virtual {
        score -= 150;
    }

    score
}

#[cfg(test)]
fn collect_ipv6_candidates(raw: &[RawInterface]) -> Vec<Ipv6Addr> {
    rank_ipv6_interfaces(raw, None)
        .into_iter()
        .map(|c| c.ip)
        .collect()
}

fn compute_allowed_hosts(
    explicit_bind: Option<IpAddr>,
    candidates: &[InterfaceCandidate],
    ipv6_candidates: &[Ipv6Addr],
) -> Vec<String> {
    let mut hosts = Vec::new();
    let include_loopback = explicit_bind.is_none_or(|ip| ip.is_loopback() || ip.is_unspecified());
    if include_loopback {
        hosts.extend([
            "127.0.0.1".to_owned(),
            "[::1]".to_owned(),
            "localhost".to_owned(),
        ]);
    }
    if let Some(ip) = explicit_bind
        && !ip.is_unspecified()
    {
        let formatted = format_host_ip(ip);
        if !hosts.contains(&formatted) {
            hosts.push(formatted);
        }
    }
    for c in candidates {
        let s = c.ip.to_string();
        if !hosts.contains(&s) {
            hosts.push(s);
        }
    }
    for v6 in ipv6_candidates {
        let s = format_host_ip(IpAddr::V6(*v6));
        if !hosts.contains(&s) {
            hosts.push(s);
        }
    }
    hosts
}

#[must_use]
pub fn format_host_ip(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}

#[must_use]
pub fn format_host_port(host: &str, port: u16) -> String {
    if host.parse::<Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn collect_os_interfaces() -> Vec<RawInterface> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    ifaces
        .into_iter()
        .map(|iface| {
            let is_up = !matches!(
                iface.oper_status,
                IfOperStatus::Down | IfOperStatus::NotPresent | IfOperStatus::LowerLayerDown
            );
            RawInterface {
                is_loopback: iface.is_loopback(),
                ip: iface.ip(),
                name: iface.name,
                is_p2p: iface.is_p2p,
                is_up,
            }
        })
        .collect()
}

/// Probe OS default outbound IPv4 address via a non-transmitting UDP connect.
pub fn probe_default_route_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket
        .connect(std::net::SocketAddr::from(([1, 1, 1, 1], 80)))
        .ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

pub fn rank_interfaces(
    raw: &[RawInterface],
    default_route_ip: Option<Ipv4Addr>,
) -> Vec<InterfaceCandidate> {
    let mut scored: Vec<InterfaceCandidate> = raw
        .iter()
        .filter_map(|iface| {
            if !iface.is_up || iface.is_loopback {
                return None;
            }
            let IpAddr::V4(ip) = iface.ip else {
                return None;
            };
            if ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
            {
                return None;
            }
            let score = score_interface(&iface.name, ip, iface.is_p2p, default_route_ip);
            Some(InterfaceCandidate {
                name: iface.name.clone(),
                ip,
                is_p2p: iface.is_p2p,
                score,
            })
        })
        .collect();

    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| subnet_tie_rank(b.ip).cmp(&subnet_tie_rank(a.ip)))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.ip.cmp(&b.ip))
    });

    // Deduplicate by IPv4 address, keeping highest-scored entry.
    let mut deduped: Vec<InterfaceCandidate> = Vec::with_capacity(scored.len());
    for candidate in scored {
        if !deduped.iter().any(|c| c.ip == candidate.ip) {
            deduped.push(candidate);
        }
    }
    deduped
}

pub fn score_interface(
    name: &str,
    ip: Ipv4Addr,
    is_p2p: bool,
    default_route_ip: Option<Ipv4Addr>,
) -> i32 {
    let lower = name.to_ascii_lowercase();
    let is_virtual = is_virtual_or_tunnel_name_lower(&lower);
    let mut score = 0;

    if is_rfc1918(ip) {
        score += 100;
    }

    if is_physical_name_lower(&lower) && !is_virtual {
        score += 40;
    }

    if default_route_ip == Some(ip) {
        score += 25;
    }

    if is_p2p || is_virtual {
        score -= 150;
    }

    if is_cgnat(ip) {
        score -= 50;
    }

    score
}

#[must_use]
pub fn is_rfc1918(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

#[must_use]
pub fn is_cgnat(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn subnet_tie_rank(ip: Ipv4Addr) -> u8 {
    let [a, b, _, _] = ip.octets();
    if a == 192 && b == 168 {
        3
    } else if a == 10 {
        2
    } else if a == 172 && (16..=31).contains(&b) {
        1
    } else {
        0
    }
}

fn is_physical_name_lower(lower: &str) -> bool {
    const PHYSICAL_PREFIXES: &[&str] = &[
        "en", "eth", "wlan", "wlp", "wlo", "wls", "wlx", "wi-fi", "wifi", "ethernet",
    ];
    PHYSICAL_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn is_virtual_or_tunnel_name_lower(lower: &str) -> bool {
    const DENY_PREFIXES: &[&str] = &[
        "utun", "wg", "tun", "tap", "zt", "podman", "br-", "bridge", "lxcbr", "lxdbr", "incusbr",
        "veth", "cni", "flannel", "virbr", "vmnet", "vboxnet",
    ];
    if lower == "lo"
        || lower
            .strip_prefix("lo")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        || lower == "ts"
        || lower
            .strip_prefix("ts")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        || DENY_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }

    const DENY_SUBSTRINGS: &[&str] = &[
        "vethernet",
        "hyper-v",
        "wsl",
        "docker",
        "tailscale",
        "wireguard",
        "zerotier",
        "virtualbox",
        "vmware",
    ];
    DENY_SUBSTRINGS.iter().any(|sub| lower.contains(sub))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(name: &str, ip: &str, is_p2p: bool, is_up: bool) -> RawInterface {
        let parsed: IpAddr = ip.parse().unwrap();
        RawInterface {
            name: name.to_owned(),
            ip: parsed,
            is_loopback: parsed.is_loopback(),
            is_p2p,
            is_up,
        }
    }

    #[test]
    fn ranks_wifi_above_docker_wireguard_tailscale_and_wsl() {
        let ifaces = vec![
            raw("lo", "127.0.0.1", false, true),
            raw("docker0", "172.17.0.1", false, true),
            raw("br-abcdef1234", "172.18.0.1", false, true),
            raw("veth9f12a3", "172.18.0.2", false, true),
            raw("utun3", "10.200.0.2", true, true),
            raw("wg0", "10.8.0.2", true, true),
            raw("tailscale0", "100.64.12.34", true, true),
            raw("vEthernet (WSL)", "172.24.128.1", false, true),
            raw("en0", "192.168.1.42", false, true),
            raw("eth0", "169.254.10.20", false, true),
            raw("wlan1", "192.168.1.99", false, false),
        ];

        let ranked = rank_interfaces(&ifaces, Some(Ipv4Addr::new(192, 168, 1, 42)));
        assert!(!ranked.is_empty());
        assert_eq!(ranked[0].name, "en0");
        assert_eq!(ranked[0].ip, Ipv4Addr::new(192, 168, 1, 42));
        assert!(ranked[0].score > 100);

        // Loopback, link-local, and down interfaces must be excluded.
        assert!(!ranked.iter().any(|c| c.ip == Ipv4Addr::new(127, 0, 0, 1)));
        assert!(
            !ranked
                .iter()
                .any(|c| c.ip == Ipv4Addr::new(169, 254, 10, 20))
        );
        assert!(
            !ranked
                .iter()
                .any(|c| c.ip == Ipv4Addr::new(192, 168, 1, 99))
        );

        // Tailscale / VPN / Docker should all score negative.
        let tailscale = ranked.iter().find(|c| c.name == "tailscale0").unwrap();
        assert!(tailscale.score < 0);
        let docker = ranked.iter().find(|c| c.name == "docker0").unwrap();
        assert!(docker.score < 0);
        let wsl = ranked.iter().find(|c| c.name == "vEthernet (WSL)").unwrap();
        assert!(wsl.score < 0);
    }

    #[test]
    fn tie_breaks_192_168_over_10_over_172_16() {
        let ifaces = vec![
            raw("eth2", "172.16.5.10", false, true),
            raw("eth1", "10.0.0.15", false, true),
            raw("eth0", "192.168.50.8", false, true),
        ];

        let ranked = rank_interfaces(&ifaces, None);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].ip, Ipv4Addr::new(192, 168, 50, 8));
        assert_eq!(ranked[1].ip, Ipv4Addr::new(10, 0, 0, 15));
        assert_eq!(ranked[2].ip, Ipv4Addr::new(172, 16, 5, 10));
    }

    #[test]
    fn windows_wifi_and_ethernet_names_score_as_physical() {
        let ifaces = vec![
            raw("vEthernet (Default Switch)", "172.25.0.1", false, true),
            raw("Wi-Fi", "192.168.1.77", false, true),
            raw("Ethernet", "10.0.0.22", false, true),
        ];
        let ranked = rank_interfaces(&ifaces, Some(Ipv4Addr::new(192, 168, 1, 77)));
        assert_eq!(ranked[0].name, "Wi-Fi");
        assert_eq!(ranked[1].name, "Ethernet");
        assert_eq!(ranked[2].name, "vEthernet (Default Switch)");
        assert!(ranked[0].score > ranked[1].score);
        assert!(ranked[1].score > ranked[2].score);
    }

    #[test]
    fn local_area_connection_is_not_penalized_as_loopback() {
        let score = score_interface(
            "Local Area Connection",
            Ipv4Addr::new(192, 168, 1, 20),
            false,
            None,
        );
        assert_eq!(score, 100);
        let lo_score = score_interface("lo0", Ipv4Addr::new(192, 168, 1, 20), false, None);
        assert!(lo_score < 0);
    }

    #[test]
    fn network_state_cycles_candidates() {
        let candidates = vec![
            InterfaceCandidate {
                name: "en0".to_owned(),
                ip: Ipv4Addr::new(192, 168, 1, 10),
                is_p2p: false,
                score: 165,
            },
            InterfaceCandidate {
                name: "eth0".to_owned(),
                ip: Ipv4Addr::new(10, 0, 0, 10),
                is_p2p: false,
                score: 140,
            },
        ];
        let state = NetworkState::from_candidates(candidates);
        assert_eq!(
            state.active_ip(),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))
        );
        state.cycle_next();
        assert_eq!(state.active_ip(), IpAddr::V4(Ipv4Addr::new(10, 0, 0, 10)));
        state.cycle_next();
        assert_eq!(
            state.active_ip(),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))
        );
    }

    #[test]
    fn explicit_non_loopback_bind_excludes_loopback_from_allowed_hosts() {
        let state = NetworkState::discover(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)));
        assert_eq!(state.allowed_hosts(), &["192.168.1.42".to_owned()]);

        let loopback = NetworkState::discover(IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(loopback.allowed_hosts().iter().any(|h| h == "127.0.0.1"));
        assert!(loopback.allowed_hosts().iter().any(|h| h == "localhost"));
    }

    #[test]
    fn collect_ipv6_candidates_skips_ipv4_mapped_and_link_local() {
        let raw = vec![
            RawInterface {
                name: "eth0".to_owned(),
                ip: IpAddr::V6("::ffff:192.168.1.5".parse().unwrap()),
                is_loopback: false,
                is_p2p: false,
                is_up: true,
            },
            RawInterface {
                name: "eth0".to_owned(),
                ip: IpAddr::V6("fe80::1".parse().unwrap()),
                is_loopback: false,
                is_p2p: false,
                is_up: true,
            },
            RawInterface {
                name: "eth0".to_owned(),
                ip: IpAddr::V6("fd00::42".parse().unwrap()),
                is_loopback: false,
                is_p2p: false,
                is_up: true,
            },
        ];
        let v6 = collect_ipv6_candidates(&raw);
        assert_eq!(v6, vec!["fd00::42".parse::<Ipv6Addr>().unwrap()]);
    }
}
