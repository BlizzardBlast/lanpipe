use std::fmt;
use std::sync::Arc;

use axum::http::{HeaderMap, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use rand::TryRngCore;
use rand::rngs::OsRng;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use time::OffsetDateTime;
use zeroize::Zeroizing;

use crate::auth::cookie::{format_set_cookie, iter_session_cookie_values};
use crate::auth::peer::{PeerInfo, PeerStore};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct AuthService {
    inner: Arc<AuthInner>,
}

struct AuthInner {
    session_secret_b64url: Zeroizing<String>,
    hmac_key: Zeroizing<[u8; 32]>,
    peers: PeerStore,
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
        let mut token_bytes = Zeroizing::new([0u8; 32]);
        let mut hmac_key = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(token_bytes.as_mut())
            .map_err(|e| std::io::Error::other(format!("OS CSPRNG failure: {e}")))?;
        OsRng
            .try_fill_bytes(hmac_key.as_mut())
            .map_err(|e| std::io::Error::other(format!("OS CSPRNG failure: {e}")))?;

        let session_secret_b64url = Zeroizing::new(URL_SAFE_NO_PAD.encode(token_bytes.as_slice()));

        // Validate HMAC initialization eagerly so runtime `compute_mac` cannot fail.
        let _ = HmacSha256::new_from_slice(hmac_key.as_slice())
            .map_err(|e| std::io::Error::other(format!("HMAC key initialization failure: {e}")))?;

        Ok(Self {
            inner: Arc::new(AuthInner {
                session_secret_b64url,
                hmac_key,
                peers: PeerStore::new(),
            }),
        })
    }

    /// Raw capability token for constructing the `/join?t=...` QR URL.
    /// NEVER log this value.
    #[must_use]
    pub fn join_token(&self) -> &str {
        &self.inner.session_secret_b64url
    }

    #[must_use]
    pub fn verify_capability_token(&self, candidate: &str) -> bool {
        let expected = self.inner.session_secret_b64url.as_bytes();
        let actual = candidate.as_bytes();
        bool::from(actual.ct_eq(expected))
    }

    pub fn register_peer(&self, user_agent: Option<&str>, tls: bool) -> (PeerInfo, String) {
        let info = self.inner.peers.insert_new(user_agent);
        let issued_unix = info.joined_at.unix_timestamp();
        let cookie_value = self.sign_cookie_value(&info.peer_id, issued_unix);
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
            self.inner.peers.mark_connected();
            return (existing, set_cookie);
        }

        let user_agent = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok());
        self.register_peer(user_agent, tls)
    }

    /// Inspects up to 8 `lanpipe_sid` cookie values across all `Cookie` headers
    /// (supporting RFC 9113 HTTP/2 split Cookie fields while bounding HMAC CPU cost).
    #[must_use]
    pub fn verify_cookie_headers(&self, headers: &HeaderMap) -> Option<PeerInfo> {
        for cookie_value in iter_session_cookie_values(headers).take(8) {
            if let Some(peer) = self.verify_cookie_value(cookie_value) {
                return Some(peer);
            }
        }
        None
    }

    #[cfg(test)]
    #[must_use]
    pub fn verify_cookie_header(&self, cookie_header: &str) -> Option<PeerInfo> {
        for val in crate::auth::cookie::iter_cookie_values_in_str(cookie_header).take(8) {
            if let Some(peer) = self.verify_cookie_value(val) {
                return Some(peer);
            }
        }
        None
    }

    #[must_use]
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

        if sig_b64.len() != 43 {
            return None;
        }
        let mut provided_mac = [0u8; 32];
        let decoded_len = URL_SAFE_NO_PAD
            .decode_slice(sig_b64.as_bytes(), &mut provided_mac)
            .ok()?;
        if decoded_len != expected_mac_len() {
            return None;
        }
        let expected_mac = self.compute_mac(peer_id, issued_str);

        if !bool::from(provided_mac.as_slice().ct_eq(expected_mac.as_slice())) {
            return None;
        }

        self.inner.peers.get(peer_id)
    }

    #[must_use]
    pub fn has_any_peer_connected(&self) -> bool {
        self.inner.peers.has_any_connected()
    }

    #[must_use]
    pub fn peer_count(&self) -> usize {
        self.inner.peers.len()
    }

    #[must_use]
    pub fn list_peers(&self) -> Vec<PeerInfo> {
        self.inner.peers.list_peers()
    }

    fn sign_cookie_value(&self, peer_id: &str, issued_unix: i64) -> String {
        let issued_str = issued_unix.to_string();
        let mac_bytes = self.compute_mac(peer_id, &issued_str);
        let sig_b64 = URL_SAFE_NO_PAD.encode(mac_bytes);
        format!("{peer_id}.{issued_str}.{sig_b64}")
    }

    fn compute_mac(&self, peer_id: &str, issued_str: &str) -> [u8; 32] {
        // Key is a fixed 32-byte array validated in `AuthService::generate()`;
        // HMAC accepts keys of any length, so `new_from_slice` cannot fail.
        let mut mac = match HmacSha256::new_from_slice(self.inner.hmac_key.as_slice()) {
            Ok(m) => m,
            Err(_) => unreachable!("HMAC-SHA256 accepts 32-byte keys"),
        };
        mac.update(peer_id.as_bytes());
        mac.update(b".");
        mac.update(issued_str.as_bytes());
        mac.finalize().into_bytes().into()
    }
}

#[inline]
const fn expected_mac_len() -> usize {
    32
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;
    use crate::auth::peer::MAX_ACTIVE_PEERS;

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
        assert!(set_cookie.contains("SameSite=Lax"));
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
