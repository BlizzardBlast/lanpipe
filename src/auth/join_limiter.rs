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

/// Bounded per-IP fixed-window limiter for failed `/join?t=...` attempts.
#[derive(Debug, Default)]
pub struct JoinFailureLimiter {
    windows: Mutex<HashMap<IpAddr, FailureWindow>>,
}

impl JoinFailureLimiter {
    #[must_use]
    pub fn retry_after_secs(&self, ip: IpAddr) -> Option<u64> {
        self.retry_after_secs_at(ip, Instant::now())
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
        self.retry_after_secs_at(ip, now).is_some()
    }

    #[must_use]
    pub fn retry_after_secs_at(&self, ip: IpAddr, now: Instant) -> Option<u64> {
        let key = ip.to_canonical();
        let mut windows = self.windows.lock();
        let entry = windows.get(&key).copied()?;
        let elapsed = now.saturating_duration_since(entry.started);
        if elapsed >= JOIN_FAILURE_WINDOW {
            windows.remove(&key);
            return None;
        }
        if entry.failures >= MAX_FAILED_JOINS_PER_WINDOW {
            let remaining = JOIN_FAILURE_WINDOW.saturating_sub(elapsed);
            Some(remaining.as_secs().max(1))
        } else {
            None
        }
    }

    pub fn record_failure_at(&self, ip: IpAddr, now: Instant) {
        let key = ip.to_canonical();
        let mut windows = self.windows.lock();
        if let Some(entry) = windows.get_mut(&key) {
            if now.saturating_duration_since(entry.started) >= JOIN_FAILURE_WINDOW {
                entry.started = now;
                entry.failures = 1;
            } else {
                entry.failures = entry.failures.saturating_add(1);
            }
            return;
        }

        if windows.len() >= MAX_TRACKED_JOIN_PEERS {
            windows.retain(|_, entry| {
                now.saturating_duration_since(entry.started) < JOIN_FAILURE_WINDOW
            });
            if windows.len() >= MAX_TRACKED_JOIN_PEERS {
                // Prefer evicting the oldest non-blocked entry so active attackers remain blocked
                // and new offending IPs are never left unthrottled (fail-closed eviction).
                let evict_key = windows
                    .iter()
                    .filter(|(_, e)| e.failures < MAX_FAILED_JOINS_PER_WINDOW)
                    .min_by(|(ka, va), (kb, vb)| {
                        va.started.cmp(&vb.started).then_with(|| ka.cmp(kb))
                    })
                    .or_else(|| {
                        windows.iter().min_by(|(ka, va), (kb, vb)| {
                            va.started.cmp(&vb.started).then_with(|| ka.cmp(kb))
                        })
                    })
                    .map(|(k, _)| *k);
                if let Some(evict) = evict_key {
                    windows.remove(&evict);
                }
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
        assert_eq!(limiter.retry_after_secs_at(ip, start), Some(60));
        // IPv4-mapped IPv6 address must share the same canonical bucket.
        let mapped = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc0a8, 0x010a));
        assert!(limiter.is_blocked_at(mapped, start));

        let mid_window = start + Duration::from_secs(25);
        assert_eq!(limiter.retry_after_secs_at(ip, mid_window), Some(35));

        let after_window = start + JOIN_FAILURE_WINDOW;
        assert!(!limiter.is_blocked_at(ip, after_window));
        assert_eq!(limiter.retry_after_secs_at(ip, after_window), None);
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
    fn enforces_tracked_peer_capacity_bound_and_still_tracks_new_offender() {
        let limiter = JoinFailureLimiter::default();
        let now = Instant::now();

        for i in 0..(MAX_TRACKED_JOIN_PEERS + 50) {
            let octets = (i as u32).to_be_bytes();
            let ip = IpAddr::V4(Ipv4Addr::new(10, octets[1], octets[2], octets[3]));
            limiter.record_failure_at(ip, now);
        }
        assert_eq!(limiter.tracked_len(), MAX_TRACKED_JOIN_PEERS);

        // New offender hitting saturated table must still be tracked and blocked after threshold.
        let attacker = IpAddr::V4(Ipv4Addr::new(192, 168, 99, 99));
        for _ in 0..MAX_FAILED_JOINS_PER_WINDOW {
            limiter.record_failure_at(attacker, now);
        }
        assert!(limiter.is_blocked_at(attacker, now));

        // Once expired, new entries evict stale windows cleanly.
        let later = now + JOIN_FAILURE_WINDOW;
        let fresh = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 99));
        limiter.record_failure_at(fresh, later);
        assert_eq!(limiter.tracked_len(), 1);
    }
}
