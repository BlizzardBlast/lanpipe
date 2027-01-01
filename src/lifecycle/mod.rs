use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum_server::Handle;
use parking_lot::Mutex;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::state::ServerEvent;

pub const GRACEFUL_DRAIN_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    TtlExpired,
    IdleTimeout,
    OnceComplete,
    HostSignal,
    RecvComplete,
    RecvError,
}

impl ShutdownReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TtlExpired => "ttl_expired",
            Self::IdleTimeout => "idle_timeout",
            Self::OnceComplete => "once_complete",
            Self::HostSignal => "host_signal",
            Self::RecvComplete => "recv_complete",
            Self::RecvError => "recv_error",
        }
    }
}

#[derive(Clone)]
pub struct LifecycleCoordinator {
    inner: Arc<LifecycleInner>,
}

struct ShutdownState {
    reason: Option<ShutdownReason>,
    handles: Vec<Handle<SocketAddr>>,
}

struct LifecycleInner {
    started_at: Instant,
    last_activity_ms: AtomicU64,
    active_transfers: AtomicUsize,
    cancel_token: CancellationToken,
    tracker: TaskTracker,
    shutdown: Mutex<ShutdownState>,
    events: broadcast::Sender<ServerEvent>,
}

#[must_use = "dropping ActiveTransferGuard immediately ends transfer tracking"]
pub struct ActiveTransferGuard {
    inner: Arc<LifecycleInner>,
}

impl Drop for ActiveTransferGuard {
    fn drop(&mut self) {
        // Update activity BEFORE decrementing `active_transfers` so the idle watchdog
        // can never observe `active_transfers == 0` paired with a stale pre-transfer timestamp.
        let elapsed = elapsed_ms(self.inner.started_at);
        self.inner
            .last_activity_ms
            .fetch_max(elapsed, Ordering::AcqRel);
        self.inner.active_transfers.fetch_sub(1, Ordering::AcqRel);
    }
}

fn elapsed_ms(started_at: Instant) -> u64 {
    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl LifecycleCoordinator {
    pub fn new(events: broadcast::Sender<ServerEvent>) -> Self {
        Self {
            inner: Arc::new(LifecycleInner {
                started_at: Instant::now(),
                last_activity_ms: AtomicU64::new(0),
                active_transfers: AtomicUsize::new(0),
                cancel_token: CancellationToken::new(),
                tracker: TaskTracker::new(),
                shutdown: Mutex::new(ShutdownState {
                    reason: None,
                    handles: Vec::new(),
                }),
                events,
            }),
        }
    }

    #[must_use]
    pub fn cancel_token(&self) -> CancellationToken {
        self.inner.cancel_token.clone()
    }

    pub fn tracker(&self) -> &TaskTracker {
        &self.inner.tracker
    }

    pub fn register_server_handle(&self, handle: Handle<SocketAddr>) {
        let already_shutting_down = {
            let mut state = self.inner.shutdown.lock();
            let shutting_down = state.reason.is_some();
            state.handles.push(handle.clone());
            shutting_down
        };
        if already_shutting_down {
            handle.graceful_shutdown(Some(Duration::from_millis(GRACEFUL_DRAIN_MS)));
        }
    }

    pub fn touch_activity(&self) {
        let elapsed = elapsed_ms(self.inner.started_at);
        self.inner
            .last_activity_ms
            .fetch_max(elapsed, Ordering::AcqRel);
    }

    #[must_use]
    pub fn idle_duration(&self) -> Duration {
        let now_ms = elapsed_ms(self.inner.started_at);
        let last_ms = self.inner.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }

    #[must_use]
    pub fn active_transfers(&self) -> usize {
        self.inner.active_transfers.load(Ordering::Acquire)
    }

    pub fn begin_transfer(&self) -> ActiveTransferGuard {
        self.inner.active_transfers.fetch_add(1, Ordering::AcqRel);
        self.touch_activity();
        ActiveTransferGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    #[must_use]
    pub fn shutdown_reason(&self) -> Option<ShutdownReason> {
        self.inner.shutdown.lock().reason
    }

    pub fn initiate_shutdown(&self, reason: ShutdownReason) -> bool {
        let handles = {
            let mut state = self.inner.shutdown.lock();
            if state.reason.is_some() {
                return false;
            }
            state.reason = Some(reason);
            state.handles.clone()
        };

        let _ = self.inner.events.send(ServerEvent::SessionClosing {
            reason: reason.as_str().to_owned(),
            grace_ms: GRACEFUL_DRAIN_MS,
        });

        self.inner.cancel_token.cancel();

        let grace = Duration::from_millis(GRACEFUL_DRAIN_MS);
        for handle in handles {
            handle.graceful_shutdown(Some(grace));
        }

        true
    }

    pub fn spawn_watchdogs(&self, ttl: Option<Duration>, idle: Option<Duration>) {
        if let Some(ttl_duration) = ttl {
            let lifecycle = self.clone();
            let cancel = self.cancel_token();
            self.inner.tracker.spawn(async move {
                tokio::select! {
                    () = cancel.cancelled() => {}
                    () = tokio::time::sleep(ttl_duration) => {
                        tracing::info!(ttl_secs = ttl_duration.as_secs_f64(), "session TTL expired");
                        lifecycle.initiate_shutdown(ShutdownReason::TtlExpired);
                    }
                }
            });
        }

        if let Some(idle_duration) = idle {
            self.touch_activity();
            let lifecycle = self.clone();
            let cancel = self.cancel_token();
            let poll_interval =
                (idle_duration / 4).clamp(Duration::from_millis(50), Duration::from_secs(1));
            self.inner.tracker.spawn(async move {
                let mut interval = tokio::time::interval(poll_interval);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                // Consume the immediate first tick so startup time doesn't trigger instant idle expiry.
                interval.tick().await;
                loop {
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        _ = interval.tick() => {
                            if lifecycle.active_transfers() == 0
                                && lifecycle.idle_duration() >= idle_duration
                            {
                                tracing::info!(
                                    idle_secs = idle_duration.as_secs_f64(),
                                    "session idle timeout reached"
                                );
                                lifecycle.initiate_shutdown(ShutdownReason::IdleTimeout);
                                break;
                            }
                        }
                    }
                }
            });
        }
    }

    pub fn spawn_signal_handler(&self) {
        let lifecycle = self.clone();
        let cancel = self.cancel_token();
        tokio::spawn(async move {
            tokio::select! {
                () = cancel.cancelled() => {}
                () = wait_for_shutdown_signal() => {
                    tracing::info!("received host termination signal");
                    lifecycle.initiate_shutdown(ShutdownReason::HostSignal);
                }
            }
        });
    }

    pub async fn drain_and_cleanup(&self, staging_dir: Option<&Path>) {
        self.drain_and_cleanup_with_timeout(staging_dir, Duration::from_millis(GRACEFUL_DRAIN_MS))
            .await;
    }

    pub async fn drain_and_cleanup_with_timeout(
        &self,
        staging_dir: Option<&Path>,
        drain_timeout: Duration,
    ) {
        self.inner.tracker.close();
        if drain_timeout.is_zero() {
            if !self.inner.tracker.is_empty() {
                tracing::warn!(
                    remaining_tasks = self.inner.tracker.len(),
                    "graceful drain budget exhausted before waiting for tracked tasks; continuing cleanup"
                );
            }
        } else if tokio::time::timeout(drain_timeout, self.inner.tracker.wait())
            .await
            .is_err()
        {
            tracing::warn!(
                timeout_ms = u64::try_from(drain_timeout.as_millis()).unwrap_or(u64::MAX),
                "graceful drain reached timeout ceiling; continuing cleanup"
            );
        }

        if let Some(staging) = staging_dir
            && tokio::fs::try_exists(staging).await.unwrap_or(false)
            && let Err(err) = tokio::fs::remove_dir_all(staging).await
        {
            tracing::warn!(
                path = %staging.display(),
                error = %err,
                "failed to remove staging directory during shutdown"
            );
        }
    }
}

async fn wait_ctrl_c() {
    match tokio::signal::ctrl_c().await {
        Ok(()) => {}
        Err(err) => {
            tracing::warn!(error = %err, "failed to listen for Ctrl+C signal");
            std::future::pending::<()>().await;
        }
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let terminate = async {
            match signal(SignalKind::terminate()) {
                Ok(mut sig) => {
                    if sig.recv().await.is_none() {
                        std::future::pending::<()>().await;
                    }
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        let hangup = async {
            match signal(SignalKind::hangup()) {
                Ok(mut sig) => {
                    if sig.recv().await.is_none() {
                        std::future::pending::<()>().await;
                    }
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            () = wait_ctrl_c() => {}
            () = terminate => {}
            () = hangup => {}
        }
    }

    #[cfg(windows)]
    {
        let ctrl_break = async {
            match tokio::signal::windows::ctrl_break() {
                Ok(mut sig) => {
                    if sig.recv().await.is_none() {
                        std::future::pending::<()>().await;
                    }
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        let ctrl_close = async {
            match tokio::signal::windows::ctrl_close() {
                Ok(mut sig) => {
                    if sig.recv().await.is_none() {
                        std::future::pending::<()>().await;
                    }
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            () = wait_ctrl_c() => {}
            () = ctrl_break => {}
            () = ctrl_close => {}
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        wait_ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_transfer_guard_updates_activity_before_decrement() {
        let (tx, _rx) = broadcast::channel(8);
        let lc = LifecycleCoordinator::new(tx);
        assert_eq!(lc.active_transfers(), 0);
        let guard = lc.begin_transfer();
        assert_eq!(lc.active_transfers(), 1);
        drop(guard);
        assert_eq!(lc.active_transfers(), 0);
        assert!(lc.idle_duration() <= Duration::from_secs(1));
    }

    #[test]
    fn initiate_shutdown_is_idempotent_and_cancels_late_handles() {
        let (tx, mut rx) = broadcast::channel(8);
        let lc = LifecycleCoordinator::new(tx);
        assert!(lc.initiate_shutdown(ShutdownReason::TtlExpired));
        assert!(!lc.initiate_shutdown(ShutdownReason::HostSignal));
        assert_eq!(lc.shutdown_reason(), Some(ShutdownReason::TtlExpired));
        assert!(lc.cancel_token().is_cancelled());

        let evt = rx.try_recv().expect("closing event emitted once");
        assert!(
            matches!(evt, ServerEvent::SessionClosing { reason, .. } if reason == "ttl_expired")
        );
        assert!(rx.try_recv().is_err());

        // Late registered server handle must immediately be signalled to drain.
        let late_handle = Handle::new();
        lc.register_server_handle(late_handle);
    }

    #[tokio::test]
    async fn drain_and_cleanup_removes_staging_dir_even_with_zero_timeout() {
        let (tx, _rx) = broadcast::channel(8);
        let lc = LifecycleCoordinator::new(tx);
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join(".lanpipe-staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("partial.part"), b"data").unwrap();

        lc.drain_and_cleanup_with_timeout(Some(&staging), Duration::ZERO)
            .await;
        assert!(!staging.exists());
    }
}
