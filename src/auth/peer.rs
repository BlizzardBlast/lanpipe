use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::RwLock;
use rand::TryRngCore;
use rand::rngs::OsRng;
use time::OffsetDateTime;

pub const MAX_ACTIVE_PEERS: usize = 256;

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub peer_id: String,
    pub peer_label: String,
    pub joined_at: OffsetDateTime,
}

/// Bounded, concurrent in-memory registry of authenticated LAN peers.
pub struct PeerStore {
    peers: RwLock<HashMap<String, PeerInfo>>,
    any_peer_connected: AtomicBool,
}

impl Default for PeerStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            peers: RwLock::new(HashMap::new()),
            any_peer_connected: AtomicBool::new(false),
        }
    }

    pub fn insert_new(&self, user_agent: Option<&str>) -> PeerInfo {
        let peer_label = parse_peer_label(user_agent);
        let mut peers = self.peers.write();
        Self::evict_oldest_if_full(&mut peers);
        let peer_id = Self::generate_unique_peer_id(&peers);
        let info = PeerInfo {
            peer_id: peer_id.clone(),
            peer_label,
            joined_at: OffsetDateTime::now_utc(),
        };
        peers.insert(peer_id, info.clone());
        drop(peers);
        self.mark_connected();
        info
    }

    #[must_use]
    pub fn get(&self, peer_id: &str) -> Option<PeerInfo> {
        self.peers.read().get(peer_id).cloned()
    }

    pub fn mark_connected(&self) {
        self.any_peer_connected.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn has_any_connected(&self) -> bool {
        self.any_peer_connected.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.peers.read().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.peers.read().is_empty()
    }

    #[must_use]
    pub fn list_peers(&self) -> Vec<PeerInfo> {
        let mut list: Vec<PeerInfo> = self.peers.read().values().cloned().collect();
        list.sort_by(|a, b| {
            b.joined_at
                .cmp(&a.joined_at)
                .then_with(|| a.peer_id.cmp(&b.peer_id))
        });
        list
    }

    fn evict_oldest_if_full(peers: &mut HashMap<String, PeerInfo>) {
        while peers.len() >= MAX_ACTIVE_PEERS {
            let oldest_key = peers
                .iter()
                .min_by_key(|(_, info)| info.joined_at)
                .map(|(key, _)| key.clone());
            match oldest_key {
                Some(key) => {
                    peers.remove(&key);
                }
                None => break,
            }
        }
    }

    fn generate_unique_peer_id(peers: &HashMap<String, PeerInfo>) -> String {
        for _ in 0..8 {
            let candidate = generate_peer_id();
            if !peers.contains_key(&candidate) {
                return candidate;
            }
        }
        generate_peer_id()
    }
}

fn generate_peer_id() -> String {
    let mut bytes = [0u8; 8];
    if OsRng.try_fill_bytes(&mut bytes).is_err() {
        let seq = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos =
            u64::try_from(OffsetDateTime::now_utc().unix_timestamp_nanos().max(0)).unwrap_or(seq);
        bytes = (nanos ^ seq.rotate_left(17)).to_le_bytes();
    }
    format!(
        "p_{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]
    )
}

#[must_use]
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
    fn parses_common_user_agents_safely() {
        assert_eq!(parse_peer_label(None), "LAN Device");
        assert_eq!(parse_peer_label(Some("curl/8.7.1")), "curl");
        assert_eq!(
            parse_peer_label(Some(
                "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/126.0.0.0 Mobile Safari/537.36"
            )),
            "Android Chrome"
        );
    }

    #[test]
    fn peer_store_bounds_memory_at_max_active_peers() {
        let store = PeerStore::new();
        assert!(store.is_empty());
        for _ in 0..(MAX_ACTIVE_PEERS + 20) {
            let _ = store.insert_new(None);
        }
        assert!(store.len() <= MAX_ACTIVE_PEERS);
        assert!(store.has_any_connected());
    }
}
