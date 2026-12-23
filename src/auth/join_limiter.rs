use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

pub const MAX_FAILED_JOINS_PER_WINDOW: u32 = 10;
pub const JOIN_FAILURE_WINDOW: Duration = Duration::from_secs(60);
pub const MAX_TRACKED_JOIN_PEERS: usize = 4096;

#[derive(Debug, Clone, Copy)]
struct FailureWindow {
    started: Instant,
    failures: u32,
}

/// Bounded per-IP sliding-window limiter for failed `/join?t=...` attempts.
#[derive(Debug, Default)]
pub struct JoinFailureLimiter {
    windows: Mutex<HashMap<IpAddr, FailureWindow>>,
}

impl JoinFailureLimiter {
    #[must_use]
    pub fn is_blocked(&self, ip: IpAddr) -> bool {
        self.is_blocked_at(ip, Instant::now())
    }

    pub fn record_failure(&self, ip: IpAddr) {
        self.record_failure_at(ip, Instant::now());
    }

    pub fn clear(&self, ip: IpAddr) {
        let key = ip.to_canonical();
        self.windows.lock().remove(&key);
    }

    #[must_use]
    pub fn is_blocked_at(&self, ip: IpAddr, now: Instant) -> bool {
        let key = ip.to_canonical();
        let mut windows = self.windows.lock();
        let Some(entry) = windows.get(&key).copied() else {
            return false;
        };
        if now.duration_since(entry.started) >= JOIN_FAILURE_WINDOW {
            windows.remove(&key);
            return false;
        }
        entry.failures >= MAX_FAILED_JOINS_PER_WINDOW
    }

    pub fn record_failure_at(&self, ip: IpAddr, now: Instant) {
        let key = ip.to_canonical();
        let mut windows = self.windows.lock();
        if let Some(entry) = windows.get_mut(&key) {
            if now.duration_since(entry.started) >= JOIN_FAILURE_WINDOW {
                entry.started = now;
                entry.failures = 1;
            } else {
                entry.failures = entry.failures.saturating_add(1);
            }
            return;
        }

        if windows.len() >= MAX_TRACKED_JOIN_PEERS {
            windows.retain(|_, entry| now.duration_since(entry.started) < JOIN_FAILURE_WINDOW);
            if windows.len() >= MAX_TRACKED_JOIN_PEERS {
                return;
            }
        }

        windows.insert(
            key,
            FailureWindow {
                started: now,
                failures: 1,
            },
        );
    }

    #[cfg(test)]
    fn tracked_len(&self) -> usize {
        self.windows.lock().len()
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    #[test]
    fn blocks_after_max_failures_and_unblocks_after_window() {
        let limiter = JoinFailureLimiter::default();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
        let start = Instant::now();

        for _ in 0..MAX_FAILED_JOINS_PER_WINDOW - 1 {
            limiter.record_failure_at(ip, start);
            assert!(!limiter.is_blocked_at(ip, start));
        }

        limiter.record_failure_at(ip, start);
        assert!(limiter.is_blocked_at(ip, start));
        // IPv4-mapped IPv6 address must share the same canonical bucket.
        let mapped = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc0a8, 0x010a));
        assert!(limiter.is_blocked_at(mapped, start));

        let after_window = start + JOIN_FAILURE_WINDOW;
        assert!(!limiter.is_blocked_at(ip, after_window));
    }

    #[test]
    fn clear_resets_failure_window() {
        let limiter = JoinFailureLimiter::default();
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let now = Instant::now();

        for _ in 0..MAX_FAILED_JOINS_PER_WINDOW {
            limiter.record_failure_at(ip, now);
        }
        assert!(limiter.is_blocked_at(ip, now));

        limiter.clear(ip);
        assert!(!limiter.is_blocked_at(ip, now));
    }

    #[test]
    fn enforces_tracked_peer_capacity_bound() {
        let limiter = JoinFailureLimiter::default();
        let now = Instant::now();

        for i in 0..(MAX_TRACKED_JOIN_PEERS + 50) {
            let octets = (i as u32).to_be_bytes();
            let ip = IpAddr::V4(Ipv4Addr::new(10, octets[1], octets[2], octets[3]));
            limiter.record_failure_at(ip, now);
        }
        assert_eq!(limiter.tracked_len(), MAX_TRACKED_JOIN_PEERS);

        // Once expired, new entries evict stale windows cleanly.
        let later = now + JOIN_FAILURE_WINDOW;
        let fresh = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 99));
        limiter.record_failure_at(fresh, later);
        assert_eq!(limiter.tracked_len(), 1);
    }
}
