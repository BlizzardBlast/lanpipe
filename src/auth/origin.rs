use std::borrow::Cow;
use std::net::Ipv6Addr;
use std::sync::Arc;

use parking_lot::RwLock;

#[derive(Clone, Copy, Debug)]
enum OriginPortScope {
    Workspace,
    Fixed(u16),
}

/// Encapsulates strict RFC 6454 `Origin` validation (`SEC-4`) isolated per listener port.
#[derive(Clone, Debug)]
pub struct OriginPolicy {
    inner: Arc<OriginPolicyInner>,
    scope: OriginPortScope,
}

#[derive(Debug)]
struct OriginPolicyInner {
    tls: bool,
    allowed_hosts: Vec<String>,
    workspace_port: RwLock<Option<u16>>,
    mdns_host: RwLock<Option<String>>,
}

impl OriginPolicy {
    #[must_use]
    pub fn new(tls: bool, allowed_hosts: Vec<String>) -> Self {
        Self {
            inner: Arc::new(OriginPolicyInner {
                tls,
                allowed_hosts,
                workspace_port: RwLock::new(None),
                mdns_host: RwLock::new(None),
            }),
            scope: OriginPortScope::Workspace,
        }
    }

    /// Returns a policy sharing host/TLS/mDNS settings but accepting only `port`
    /// (preventing cross-port access between `--proxy` listeners and the Workspace API).
    #[must_use]
    pub fn for_port(&self, port: u16) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            scope: OriginPortScope::Fixed(port),
        }
    }

    pub fn register_bound_port(&self, port: u16) {
        *self.inner.workspace_port.write() = Some(port);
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

        let port_allowed = match self.scope {
            OriginPortScope::Workspace => {
                self.inner.workspace_port.read().is_some_and(|p| p == port)
            }
            OriginPortScope::Fixed(expected) => port == expected,
        };
        if !port_allowed {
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
            .any(|allowed| allowed.eq_ignore_ascii_case(host.as_ref()))
    }
}

fn parse_origin(origin: &str) -> Option<(&str, Cow<'_, str>, u16)> {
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
        let parsed_v6: Ipv6Addr = ipv6_inner.parse().ok()?;
        let host = Cow::Owned(format!("[{parsed_v6}]"));
        let port = if after_bracket.is_empty() {
            default_port
        } else {
            let port_str = after_bracket.strip_prefix(':')?;
            parse_origin_port(port_str)?
        };
        return Some((scheme, host, port));
    }

    match authority.rsplit_once(':') {
        Some((host, port_str)) => {
            if host.is_empty() || host.contains(':') {
                return None;
            }
            let port = parse_origin_port(port_str)?;
            Some((scheme, Cow::Borrowed(host), port))
        }
        None => Some((scheme, Cow::Borrowed(authority), default_port)),
    }
}

fn parse_origin_port(port_str: &str) -> Option<u16> {
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    port_str.parse::<u16>().ok()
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
        assert!(policy.is_allowed("http://[0:0:0:0:0:0:0:1]:49152"));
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

    #[test]
    fn workspace_and_proxy_origin_policies_are_isolated_per_port() {
        let workspace = OriginPolicy::new(false, vec!["127.0.0.1".to_owned()]);
        workspace.register_bound_port(49152);
        let proxy_a = workspace.for_port(49153);
        let proxy_b = workspace.for_port(49154);

        workspace.set_mdns_host(Some("lanpipe-1234.local".to_owned()));

        assert!(workspace.is_allowed("http://127.0.0.1:49152"));
        assert!(workspace.is_allowed("http://lanpipe-1234.local:49152"));
        assert!(!workspace.is_allowed("http://127.0.0.1:49153"));
        assert!(!workspace.is_allowed("http://127.0.0.1:49154"));

        assert!(proxy_a.is_allowed("http://127.0.0.1:49153"));
        assert!(proxy_a.is_allowed("http://lanpipe-1234.local:49153"));
        assert!(!proxy_a.is_allowed("http://127.0.0.1:49152"));
        assert!(!proxy_a.is_allowed("http://127.0.0.1:49154"));

        assert!(proxy_b.is_allowed("http://127.0.0.1:49154"));
        assert!(!proxy_b.is_allowed("http://127.0.0.1:49152"));
        assert!(!proxy_b.is_allowed("http://127.0.0.1:49153"));
    }
}
