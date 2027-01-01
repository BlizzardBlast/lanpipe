use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use tokio::sync::{Mutex, MutexGuard};

use crate::lifecycle::LifecycleCoordinator;
use crate::transfer::path_guard::{STAGING_DIR_NAME, SanitizedRelPath};

pub const UPLOAD_SESSION_TTL: Duration = Duration::from_secs(5 * 60);
pub const EVICTION_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
pub const MAX_ACTIVE_UPLOAD_SESSIONS: usize = 1024;

/// Read-only snapshot of an in-flight `tus` upload for host telemetry (`--tui`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveUploadSnapshot {
    pub name: String,
    pub committed_bytes: u64,
    pub total_bytes: u64,
}

/// Manages active resumable `tus` upload sessions, quota reservations, and `.lanpipe-staging/`.
pub struct UploadManager {
    canonical_drop_root: PathBuf,
    staging_dir: PathBuf,
    max_upload_bytes: u64,
    used_and_reserved_bytes: AtomicU64,
    active_session_slots: AtomicUsize,
    sessions: DashMap<String, Arc<UploadSession>>,
    finalize_lock: Mutex<()>,
    started_at: Instant,
}

/// Per-upload state tracked across resumable `HEAD` / `PATCH` / `DELETE` requests.
pub struct UploadSession {
    pub id: String,
    pub target_rel_path: SanitizedRelPath,
    pub total_length: u64,
    pub committed_offset: AtomicU64,
    pub write_lock: Arc<Mutex<()>>,
    pub staging_path: PathBuf,
    pub raw_metadata: Option<String>,
    last_activity_ms: AtomicU64,
}

impl UploadSession {
    pub(crate) fn new(
        id: String,
        target_rel_path: SanitizedRelPath,
        total_length: u64,
        staging_path: PathBuf,
        raw_metadata: Option<String>,
        started_at: Instant,
    ) -> Self {
        let now_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        Self {
            id,
            target_rel_path,
            total_length,
            committed_offset: AtomicU64::new(0),
            write_lock: Arc::new(Mutex::new(())),
            staging_path,
            raw_metadata,
            last_activity_ms: AtomicU64::new(now_ms),
        }
    }

    fn touch(&self, started_at: Instant) {
        let elapsed = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_activity_ms.fetch_max(elapsed, Ordering::AcqRel);
    }

    fn idle_duration(&self, started_at: Instant) -> Duration {
        let now_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last_ms = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }
}

pub(crate) struct UploadReservationGuard<'a> {
    uploads: &'a UploadManager,
    bytes: u64,
    slot_acquired: bool,
    committed: bool,
}

impl<'a> UploadReservationGuard<'a> {
    pub(crate) fn new(uploads: &'a UploadManager, bytes: u64) -> Self {
        Self {
            uploads,
            bytes,
            slot_acquired: false,
            committed: false,
        }
    }

    pub(crate) fn mark_slot_acquired(&mut self) {
        self.slot_acquired = true;
    }

    pub(crate) fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for UploadReservationGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.uploads.release_reservation(self.bytes);
            if self.slot_acquired {
                self.uploads.release_session_slot();
            }
        }
    }
}

impl UploadManager {
    /// Initializes the drop root directory without eagerly creating `.lanpipe-staging/`.
    pub fn new(drop_dir: &Path, max_upload_bytes: u64) -> io::Result<Self> {
        std::fs::create_dir_all(drop_dir)?;
        let canonical_drop_root = std::fs::canonicalize(drop_dir)?;
        let staging_dir = canonical_drop_root.join(STAGING_DIR_NAME);
        Ok(Self {
            canonical_drop_root,
            staging_dir,
            max_upload_bytes,
            used_and_reserved_bytes: AtomicU64::new(0),
            active_session_slots: AtomicUsize::new(0),
            sessions: DashMap::new(),
            finalize_lock: Mutex::new(()),
            started_at: Instant::now(),
        })
    }

    #[must_use]
    pub fn canonical_drop_root(&self) -> &Path {
        &self.canonical_drop_root
    }

    #[must_use]
    pub fn staging_dir(&self) -> &Path {
        &self.staging_dir
    }

    #[must_use]
    pub fn active_upload_snapshots(&self) -> Vec<ActiveUploadSnapshot> {
        let mut items: Vec<ActiveUploadSnapshot> = self
            .sessions
            .iter()
            .map(|entry| {
                let session = entry.value();
                ActiveUploadSnapshot {
                    name: session.target_rel_path.as_str().to_owned(),
                    committed_bytes: session.committed_offset.load(Ordering::Acquire),
                    total_bytes: session.total_length,
                }
            })
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    }

    #[must_use]
    pub fn try_reserve(&self, bytes: u64) -> bool {
        let mut current = self.used_and_reserved_bytes.load(Ordering::Acquire);
        loop {
            let Some(next) = current.checked_add(bytes) else {
                return false;
            };
            if next > self.max_upload_bytes {
                return false;
            }
            match self.used_and_reserved_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn release_reservation(&self, bytes: u64) {
        let mut current = self.used_and_reserved_bytes.load(Ordering::Acquire);
        loop {
            let next = current.saturating_sub(bytes);
            match self.used_and_reserved_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    #[must_use]
    pub fn remaining_quota_bytes(&self) -> u64 {
        let used = self.used_and_reserved_bytes.load(Ordering::Acquire);
        self.max_upload_bytes.saturating_sub(used)
    }

    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions.len()
    }

    #[must_use]
    pub fn try_acquire_session_slot(&self) -> bool {
        self.try_acquire_session_slot_with_cap(MAX_ACTIVE_UPLOAD_SESSIONS)
    }

    fn try_acquire_session_slot_with_cap(&self, cap: usize) -> bool {
        let mut current = self.active_session_slots.load(Ordering::Acquire);
        loop {
            if current >= cap {
                return false;
            }
            match self.active_session_slots.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn release_session_slot(&self) {
        let mut current = self.active_session_slots.load(Ordering::Acquire);
        loop {
            let next = current.saturating_sub(1);
            match self.active_session_slots.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    pub(crate) fn insert_session(&self, session: Arc<UploadSession>) {
        self.sessions.insert(session.id.clone(), session);
    }

    pub(crate) fn contains_session(&self, id: &str) -> bool {
        self.sessions.contains_key(id)
    }

    pub(crate) fn get_session(&self, id: &str) -> Option<Arc<UploadSession>> {
        self.sessions.get(id).map(|entry| Arc::clone(entry.value()))
    }

    pub(crate) fn started_at(&self) -> Instant {
        self.started_at
    }

    pub(crate) fn touch_session(&self, session: &UploadSession) {
        session.touch(self.started_at);
    }

    pub(crate) fn remove_session_release_slot(&self, id: &str) -> bool {
        if self.sessions.remove(id).is_some() {
            self.release_session_slot();
            true
        } else {
            false
        }
    }

    pub(crate) async fn discard_session(&self, session: &UploadSession) -> bool {
        let removed = self.remove_session_release_slot(&session.id);
        if removed {
            remove_staging_file_quietly(&session.staging_path).await;
            self.release_reservation(session.total_length);
        }
        removed
    }

    pub(crate) async fn lock_finalize(&self) -> MutexGuard<'_, ()> {
        self.finalize_lock.lock().await
    }

    /// Periodically evicts abandoned upload sessions idle beyond `UPLOAD_SESSION_TTL` (`NFR-5`).
    pub fn spawn_eviction_task(self: &Arc<Self>, lifecycle: &LifecycleCoordinator) {
        let manager = Arc::clone(self);
        let cancel = lifecycle.cancel_token();
        lifecycle.tracker().spawn(async move {
            let mut interval = tokio::time::interval(EVICTION_SWEEP_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate tick at t=0.
            interval.tick().await;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = interval.tick() => {
                        manager.evict_expired_sessions().await;
                    }
                }
            }
        });
    }

    async fn evict_expired_sessions(&self) {
        let expired: Vec<(String, Arc<UploadSession>)> = self
            .sessions
            .iter()
            .filter_map(|entry| {
                let session = Arc::clone(entry.value());
                (session.idle_duration(self.started_at) >= UPLOAD_SESSION_TTL)
                    .then(|| (entry.key().clone(), session))
            })
            .collect();

        for (id, session) in expired {
            let Ok(_guard) = session.write_lock.try_lock() else {
                continue;
            };
            if session.idle_duration(self.started_at) < UPLOAD_SESSION_TTL {
                continue;
            }
            if self.discard_session(&session).await {
                tracing::debug!(upload_id = %id, "evicted expired tus upload session");
            }
        }
    }
}

pub(crate) async fn remove_staging_file_quietly(path: &Path) {
    if let Err(err) = tokio::fs::remove_file(path).await
        && err.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "failed to remove staging file"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_slot_cap_is_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = UploadManager::new(dir.path(), 100_000).unwrap();

        assert!(mgr.try_acquire_session_slot_with_cap(2));
        assert!(mgr.try_acquire_session_slot_with_cap(2));
        assert!(!mgr.try_acquire_session_slot_with_cap(2));
        mgr.release_session_slot();
        assert!(mgr.try_acquire_session_slot_with_cap(2));
    }

    #[test]
    fn quota_reservation_enforces_cap_and_releases_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = UploadManager::new(dir.path(), 1000).unwrap();

        assert!(!mgr.staging_dir().exists(), "staging must be lazy");
        assert_eq!(mgr.remaining_quota_bytes(), 1000);

        assert!(mgr.try_reserve(600));
        assert_eq!(mgr.remaining_quota_bytes(), 400);
        assert!(!mgr.try_reserve(401));
        assert!(mgr.try_reserve(400));
        assert_eq!(mgr.remaining_quota_bytes(), 0);

        mgr.release_reservation(600);
        assert_eq!(mgr.remaining_quota_bytes(), 600);
        // Saturating release cannot underflow
        mgr.release_reservation(9999);
        assert_eq!(mgr.remaining_quota_bytes(), 1000);
    }
}
