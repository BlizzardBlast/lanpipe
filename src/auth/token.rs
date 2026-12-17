use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::{HeaderMap, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dashmap::DashMap;
use hmac::{Hmac, Mac};
use rand::TryRngCore;
use rand::rngs::OsRng;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use time::OffsetDateTime;

type HmacSha256 = Hmac<Sha256>;

pub const COOKIE_NAME: &str = "lanpipe_sid";
pub const MAX_ACTIVE_PEERS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub peer_id: String,
    pub peer_label: String,
    pub joined_at: OffsetDateTime,
}

#[derive(Clone)]
pub struct AuthService {
    inner: Arc<AuthInner>,
}

struct AuthInner {
    session_secret_b64url: String,
    hmac_key: [u8; 32],
    peers: DashMap<String, PeerInfo>,
    any_peer_connected: AtomicBool,
}

impl fmt::Debug for AuthService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthService")
            .field("session_secret_b64url", &"<redacted>")
            .field("hmac_key", &"<redacted>")
            .field("peer_count", &self.inner.peers.len())
            .finish()
    }
}

impl AuthService {
    pub fn generate() -> Result<Self, std::io::Error> {
        let mut token_bytes = [0u8; 32];
        let mut hmac_key = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut token_bytes)
            .map_err(|e| std::io::Error::other(format!("OS CSPRNG failure: {e}")))?;
        OsRng
            .try_fill_bytes(&mut hmac_key)
            .map_err(|e| std::io::Error::other(format!("OS CSPRNG failure: {e}")))?;

        let session_secret_b64url = URL_SAFE_NO_PAD.encode(token_bytes);

        Ok(Self {
            inner: Arc::new(AuthInner {
                session_secret_b64url,
                hmac_key,
                peers: DashMap::new(),
                any_peer_connected: AtomicBool::new(false),
            }),
        })
    }

    /// Raw capability token for constructing the `/join?t=...` QR URL.
    /// NEVER log this value.
    pub fn join_token(&self) -> &str {
        &self.inner.session_secret_b64url
    }

    pub fn verify_capability_token(&self, candidate: &str) -> bool {
        let expected = self.inner.session_secret_b64url.as_bytes();
        let actual = candidate.as_bytes();
        if actual.len() != expected.len() {
            return false;
        }
        bool::from(actual.ct_eq(expected))
    }

    pub fn register_peer(&self, user_agent: Option<&str>, tls: bool) -> (PeerInfo, String) {
        self.evict_oldest_peer_if_full();
        let peer_id = self.generate_unique_peer_id();
        let peer_label = parse_peer_label(user_agent);
        let now = OffsetDateTime::now_utc();
        let issued_unix = now.unix_timestamp();

        let info = PeerInfo {
            peer_id: peer_id.clone(),
            peer_label,
            joined_at: now,
        };
        self.inner.peers.insert(peer_id.clone(), info.clone());
        self.inner.any_peer_connected.store(true, Ordering::Release);

        let cookie_value = self.sign_cookie_value(&peer_id, issued_unix);
        let set_cookie = format_set_cookie(&cookie_value, tls);

        (info, set_cookie)
    }

    /// Reuses an existing valid peer session cookie when re-visiting `/join?t=...`,
    /// otherwise registers a new bounded peer entry.
    pub fn join_or_refresh_peer(&self, headers: &HeaderMap, tls: bool) -> (PeerInfo, String) {
        if let Some(existing) = self.verify_cookie_headers(headers) {
            let issued_unix = OffsetDateTime::now_utc().unix_timestamp();
            let cookie_value = self.sign_cookie_value(&existing.peer_id, issued_unix);
            let set_cookie = format_set_cookie(&cookie_value, tls);
            self.inner.any_peer_connected.store(true, Ordering::Release);
            return (existing, set_cookie);
        }

        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok());
        self.register_peer(user_agent, tls)
    }

    /// Inspects all `Cookie` headers (supporting RFC 9113 HTTP/2 split Cookie fields).
    pub fn verify_cookie_headers(&self, headers: &HeaderMap) -> Option<PeerInfo> {
        for raw in headers.get_all(header::COOKIE) {
            if let Ok(cookie_header) = raw.to_str()
                && let Some(peer) = self.verify_cookie_header(cookie_header)
            {
                return Some(peer);
            }
        }
        None
    }

    pub fn verify_cookie_header(&self, cookie_header: &str) -> Option<PeerInfo> {
        let value = extract_cookie_value(cookie_header, COOKIE_NAME)?;
        self.verify_cookie_value(value)
    }

    pub fn peer_count(&self) -> usize {
        self.inner.peers.len()
    }

    fn evict_oldest_peer_if_full(&self) {
        while self.inner.peers.len() >= MAX_ACTIVE_PEERS {
            let oldest_key = self
                .inner
                .peers
                .iter()
                .min_by_key(|entry| entry.value().joined_at)
                .map(|entry| entry.key().clone());
            match oldest_key {
                Some(key) => {
                    self.inner.peers.remove(&key);
                }
                None => break,
            }
        }
    }

    fn generate_unique_peer_id(&self) -> String {
        for _ in 0..8 {
            let candidate = generate_peer_id();
            if !self.inner.peers.contains_key(&candidate) {
                return candidate;
            }
        }
        generate_peer_id()
    }

    pub fn verify_cookie_value(&self, cookie_value: &str) -> Option<PeerInfo> {
        let mut parts = cookie_value.split('.');
        let peer_id = parts.next()?;
        let issued_str = parts.next()?;
        let sig_b64 = parts.next()?;
        if parts.next().is_some() {
            return None;
        }

        if peer_id.is_empty() || issued_str.parse::<i64>().is_err() {
            return None;
        }

        let provided_mac = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
        let expected_mac = self.compute_mac(peer_id, issued_str);

        if provided_mac.len() != expected_mac.len() {
            return None;
        }
        if !bool::from(provided_mac.as_slice().ct_eq(expected_mac.as_slice())) {
            return None;
        }

        self.inner.peers.get(peer_id).map(|entry| entry.clone())
    }

    pub fn has_any_peer_connected(&self) -> bool {
        self.inner.any_peer_connected.load(Ordering::Acquire)
    }

    fn sign_cookie_value(&self, peer_id: &str, issued_unix: i64) -> String {
        let issued_str = issued_unix.to_string();
        let mac_bytes = self.compute_mac(peer_id, &issued_str);
        let sig_b64 = URL_SAFE_NO_PAD.encode(mac_bytes);
        format!("{peer_id}.{issued_str}.{sig_b64}")
    }

    fn compute_mac(&self, peer_id: &str, issued_str: &str) -> [u8; 32] {
        // Key length is fixed at 32 bytes; HMAC-SHA256 accepts any key size.
        let mut mac = match HmacSha256::new_from_slice(&self.inner.hmac_key) {
            Ok(m) => m,
            Err(_) => unreachable!("HMAC-SHA256 accepts 32-byte keys"),
        };
        mac.update(peer_id.as_bytes());
        mac.update(b".");
        mac.update(issued_str.as_bytes());
        mac.finalize().into_bytes().into()
    }
}

fn generate_peer_id() -> String {
    let mut bytes = [0u8; 8];
    if OsRng.try_fill_bytes(&mut bytes).is_err() {
        let nanos = OffsetDateTime::now_utc().unix_timestamp_nanos();
        bytes = (nanos as u64).to_le_bytes();
    }
    format!(
        "p_{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]
    )
}

fn format_set_cookie(cookie_value: &str, tls: bool) -> String {
    if tls {
        format!("{COOKIE_NAME}={cookie_value}; HttpOnly; SameSite=Strict; Path=/; Secure")
    } else {
        format!("{COOKIE_NAME}={cookie_value}; HttpOnly; SameSite=Strict; Path=/")
    }
}

fn extract_cookie_value<'a>(cookie_header: &'a str, target_name: &str) -> Option<&'a str> {
    for pair in cookie_header.split(';') {
        let trimmed = pair.trim();
        if let Some((name, val)) = trimmed.split_once('=')
            && name.trim() == target_name
        {
            return Some(val.trim());
        }
    }
    None
}

pub fn parse_peer_label(user_agent: Option<&str>) -> String {
    let Some(ua) = user_agent else {
        return "LAN Device".to_owned();
    };
    let lower = ua.to_ascii_lowercase();

    if lower.contains("curl/") {
        return "curl".to_owned();
    }
    if lower.contains("wget/") {
        return "wget".to_owned();
    }

    let device = if lower.contains("iphone") {
        "iPhone"
    } else if lower.contains("ipad") {
        "iPad"
    } else if lower.contains("android") {
        "Android"
    } else if lower.contains("macintosh") || lower.contains("mac os x") {
        "macOS"
    } else if lower.contains("windows") {
        "Windows"
    } else if lower.contains("linux") {
        "Linux"
    } else {
        ""
    };

    let browser = if lower.contains("edg/") || lower.contains("edgios") {
        "Edge"
    } else if lower.contains("firefox/") || lower.contains("fxios") {
        "Firefox"
    } else if lower.contains("crios") || lower.contains("chrome/") {
        "Chrome"
    } else if lower.contains("safari/") {
        "Safari"
    } else {
        ""
    };

    match (device, browser) {
        ("", "") => "LAN Device".to_owned(),
        (d, "") => d.to_owned(),
        ("", b) => b.to_owned(),
        (d, b) => format!("{d} {b}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_token_is_43_chars_and_verifies_in_constant_time() {
        let auth = AuthService::generate().unwrap();
        let token = auth.join_token().to_owned();
        assert_eq!(token.len(), 43);
        assert!(auth.verify_capability_token(&token));
        assert!(!auth.verify_capability_token("wrong"));

        let mut tampered = token.into_bytes();
        tampered[0] = if tampered[0] == b'A' { b'B' } else { b'A' };
        let tampered_str = String::from_utf8(tampered).unwrap();
        assert!(!auth.verify_capability_token(&tampered_str));
    }

    #[test]
    fn cookie_signing_and_tamper_detection() {
        let auth = AuthService::generate().unwrap();
        let (peer, set_cookie) = auth.register_peer(
            Some("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1"),
            false,
        );
        assert_eq!(peer.peer_label, "iPhone Safari");
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        assert!(set_cookie.contains("Path=/"));
        assert!(!set_cookie.contains("Secure"));
        assert!(!set_cookie.contains("Domain="));

        let cookie_pair = set_cookie.split(';').next().unwrap();
        let verified = auth.verify_cookie_header(cookie_pair).unwrap();
        assert_eq!(verified.peer_id, peer.peer_id);

        // Tamper signature
        let tampered = format!("{cookie_pair}x");
        assert!(auth.verify_cookie_header(&tampered).is_none());

        // Different AuthService instance (different HMAC key) rejects cookie
        let other = AuthService::generate().unwrap();
        assert!(other.verify_cookie_header(cookie_pair).is_none());
    }

    #[test]
    fn tls_sets_secure_cookie_attribute() {
        let auth = AuthService::generate().unwrap();
        let (_, set_cookie) = auth.register_peer(None, true);
        assert!(set_cookie.contains("Secure"));
    }

    #[test]
    fn debug_impl_redacts_secrets() {
        let auth = AuthService::generate().unwrap();
        let dbg = format!("{auth:?}");
        assert!(!dbg.contains(auth.join_token()));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn verify_cookie_headers_handles_http2_split_cookie_fields() {
        use axum::http::HeaderValue;

        let auth = AuthService::generate().unwrap();
        let (peer, set_cookie) = auth.register_peer(Some("curl/8.0"), false);
        let cookie_pair = set_cookie.split(';').next().unwrap();

        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, HeaderValue::from_static("other_app=abc123"));
        headers.append(header::COOKIE, HeaderValue::from_str(cookie_pair).unwrap());

        let verified = auth.verify_cookie_headers(&headers).unwrap();
        assert_eq!(verified.peer_id, peer.peer_id);
    }

    #[test]
    fn join_or_refresh_reuses_peer_and_enforces_peer_cap() {
        use axum::http::HeaderValue;

        let auth = AuthService::generate().unwrap();
        let (peer1, set_cookie1) = auth.register_peer(Some("curl/8.0"), false);
        let cookie_pair = set_cookie1.split(';').next().unwrap();

        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie_pair).unwrap());
        let (peer2, _) = auth.join_or_refresh_peer(&headers, false);
        assert_eq!(peer1.peer_id, peer2.peer_id);
        assert_eq!(auth.peer_count(), 1);

        // Exceeding MAX_ACTIVE_PEERS evicts oldest peers so memory stays bounded.
        for _ in 0..(MAX_ACTIVE_PEERS + 16) {
            let _ = auth.register_peer(None, false);
        }
        assert!(auth.peer_count() <= MAX_ACTIVE_PEERS);
    }
}
