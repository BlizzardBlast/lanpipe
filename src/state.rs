use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::RwLock;
use serde::Serialize;
use tokio::sync::{Semaphore, broadcast};
use uuid::Uuid;

use crate::auth::AuthService;
use crate::cli::SessionConfig;
use crate::lifecycle::LifecycleCoordinator;
use crate::net::interfaces::NetworkState;

pub const MAX_CONCURRENT_TRANSFERS: usize = 8;
pub const EVENTS_CHANNEL_CAPACITY: usize = 256;

#[derive(Debug, Clone, Serialize)]
pub struct ProxyStatus {
    pub name: String,
    #[serde(skip_serializing)]
    pub upstream_host: String,
    pub upstream_port: u16,
    pub lan_port: u16,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum ServerEvent {
    SessionClosing {
        reason: String,
        grace_ms: u64,
    },
    ProxyHealth {
        name: String,
        lan_port: u16,
        online: bool,
    },
}

pub struct AppState {
    pub session_id: Uuid,
    pub config: SessionConfig,
    pub auth: AuthService,
    pub network: NetworkState,
    pub bound_ports: RwLock<HashSet<u16>>,
    pub mdns_host: RwLock<Option<String>>,
    pub proxies: RwLock<Vec<ProxyStatus>>,
    pub events: broadcast::Sender<ServerEvent>,
    pub transfer_permits: Arc<Semaphore>,
    pub lifecycle: LifecycleCoordinator,
}

impl AppState {
    pub fn new(config: SessionConfig) -> Result<Arc<Self>, std::io::Error> {
        let auth = AuthService::generate()?;
        let network = NetworkState::discover(config.bind_ip);
        let (events, _) = broadcast::channel(EVENTS_CHANNEL_CAPACITY);
        let lifecycle = LifecycleCoordinator::new(events.clone());

        Ok(Arc::new(Self {
            session_id: Uuid::now_v7(),
            config,
            auth,
            network,
            bound_ports: RwLock::new(HashSet::new()),
            mdns_host: RwLock::new(None),
            proxies: RwLock::new(Vec::new()),
            events,
            transfer_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_TRANSFERS)),
            lifecycle,
        }))
    }

    pub fn register_bound_port(&self, port: u16) {
        self.bound_ports.write().insert(port);
    }

    pub fn set_mdns_host(&self, host: Option<String>) {
        *self.mdns_host.write() = host;
    }

    pub fn remaining_upload_bytes(&self) -> u64 {
        self.config.max_upload_bytes
    }

    /// Strict RFC 6454 Origin verification (`SEC-4`).
    pub fn is_origin_allowed(&self, origin: &str) -> bool {
        let Some((scheme, host, port)) = parse_origin(origin) else {
            return false;
        };

        let expected_scheme = if self.config.tls { "https" } else { "http" };
        if !scheme.eq_ignore_ascii_case(expected_scheme) {
            return false;
        }

        if !self.bound_ports.read().contains(&port) {
            return false;
        }

        if let Some(ref mdns) = *self.mdns_host.read()
            && host.eq_ignore_ascii_case(mdns)
        {
            return true;
        }

        let allowed_hosts = self.network.allowed_hosts();
        allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    }
}

fn parse_origin(origin: &str) -> Option<(&str, &str, u16)> {
    let (scheme, authority) = origin.split_once("://")?;
    let default_port: u16 = if scheme.eq_ignore_ascii_case("http") {
        80
    } else if scheme.eq_ignore_ascii_case("https") {
        443
    } else {
        return None;
    };

    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| b == b'/' || b == b'?' || b == b'#' || b == b'@' || b <= 0x20 || b == 0x7F)
    {
        return None;
    }

    if let Some(rest) = authority.strip_prefix('[') {
        let (ipv6_inner, after_bracket) = rest.split_once(']')?;
        if ipv6_inner.is_empty() {
            return None;
        }
        let host = &authority[..ipv6_inner.len() + 2];
        let port = if after_bracket.is_empty() {
            default_port
        } else {
            let port_str = after_bracket.strip_prefix(':')?;
            port_str.parse::<u16>().ok()?
        };
        return Some((scheme, host, port));
    }

    match authority.rsplit_once(':') {
        Some((host, port_str)) => {
            if host.is_empty() || host.contains(':') {
                return None;
            }
            let port = port_str.parse::<u16>().ok()?;
            Some((scheme, host, port))
        }
        None => Some((scheme, authority, default_port)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    #[test]
    fn origin_validation_accepts_bound_lan_and_rejects_evil_or_wrong_port() {
        let cli = Cli::try_parse_from(["lanpipe", "--bind", "127.0.0.1"]).unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        let state = AppState::new(cfg).unwrap();
        state.register_bound_port(49152);

        assert!(state.is_origin_allowed("http://127.0.0.1:49152"));
        assert!(state.is_origin_allowed("http://localhost:49152"));

        assert!(!state.is_origin_allowed("https://127.0.0.1:49152"));
        assert!(!state.is_origin_allowed("http://127.0.0.1:49153"));
        assert!(!state.is_origin_allowed("http://evil.example:49152"));
        assert!(!state.is_origin_allowed("https://evil.example"));
        assert!(!state.is_origin_allowed("null"));
        assert!(!state.is_origin_allowed("http://127.0.0.1:49152/path"));
        assert!(!state.is_origin_allowed("http://user@127.0.0.1:49152"));
    }
}
