use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::RwLock;

/// Encapsulates strict RFC 6454 `Origin` validation (`SEC-4`).
#[derive(Clone, Debug)]
pub struct OriginPolicy {
    inner: Arc<OriginPolicyInner>,
}

#[derive(Debug)]
struct OriginPolicyInner {
    tls: bool,
    allowed_hosts: Vec<String>,
    bound_ports: RwLock<HashSet<u16>>,
    mdns_host: RwLock<Option<String>>,
}

impl OriginPolicy {
    #[must_use]
    pub fn new(tls: bool, allowed_hosts: Vec<String>) -> Self {
        Self {
            inner: Arc::new(OriginPolicyInner {
                tls,
                allowed_hosts,
                bound_ports: RwLock::new(HashSet::new()),
                mdns_host: RwLock::new(None),
            }),
        }
    }

    pub fn register_bound_port(&self, port: u16) {
        self.inner.bound_ports.write().insert(port);
    }

    pub fn set_mdns_host(&self, host: Option<String>) {
        *self.inner.mdns_host.write() = host;
    }

    #[must_use]
    pub fn is_allowed(&self, origin: &str) -> bool {
        let Some((scheme, host, port)) = parse_origin(origin) else {
            return false;
        };

        let expected_scheme = if self.inner.tls { "https" } else { "http" };
        if !scheme.eq_ignore_ascii_case(expected_scheme) {
            return false;
        }

        if !self.inner.bound_ports.read().contains(&port) {
            return false;
        }

        if let Some(ref mdns) = *self.inner.mdns_host.read()
            && host.eq_ignore_ascii_case(mdns)
        {
            return true;
        }

        self.inner
            .allowed_hosts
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

    #[test]
    fn origin_policy_accepts_bound_hosts_and_rejects_evil_or_mismatched() {
        let policy = OriginPolicy::new(
            false,
            vec![
                "127.0.0.1".to_owned(),
                "localhost".to_owned(),
                "[::1]".to_owned(),
            ],
        );
        policy.register_bound_port(49152);
        policy.set_mdns_host(Some("lanpipe-a4f2.local".to_owned()));

        assert!(policy.is_allowed("http://127.0.0.1:49152"));
        assert!(policy.is_allowed("http://localhost:49152"));
        assert!(policy.is_allowed("http://[::1]:49152"));
        assert!(policy.is_allowed("http://lanpipe-a4f2.local:49152"));

        assert!(!policy.is_allowed("https://127.0.0.1:49152"));
        assert!(!policy.is_allowed("http://127.0.0.1:49153"));
        assert!(!policy.is_allowed("http://evil.example:49152"));
        assert!(!policy.is_allowed("https://evil.example"));
        assert!(!policy.is_allowed("null"));
        assert!(!policy.is_allowed("http://127.0.0.1:49152/path"));
        assert!(!policy.is_allowed("http://user@127.0.0.1:49152"));
    }

    #[test]
    fn origin_policy_handles_default_ports() {
        let http_policy = OriginPolicy::new(false, vec!["192.168.1.42".to_owned()]);
        http_policy.register_bound_port(80);
        assert!(http_policy.is_allowed("http://192.168.1.42"));
        assert!(http_policy.is_allowed("http://192.168.1.42:80"));
        assert!(!http_policy.is_allowed("https://192.168.1.42"));

        let https_policy = OriginPolicy::new(true, vec!["192.168.1.42".to_owned()]);
        https_policy.register_bound_port(443);
        assert!(https_policy.is_allowed("https://192.168.1.42"));
        assert!(!https_policy.is_allowed("http://192.168.1.42"));
    }
}
