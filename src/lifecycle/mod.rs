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
}

impl ShutdownReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TtlExpired => "ttl_expired",
            Self::IdleTimeout => "idle_timeout",
            Self::OnceComplete => "once_complete",
            Self::HostSignal => "host_signal",
            Self::RecvComplete => "recv_complete",
        }
    }
}

#[derive(Clone)]
pub struct LifecycleCoordinator {
    inner: Arc<LifecycleInner>,
}

struct LifecycleInner {
    started_at: Instant,
    last_activity_ms: AtomicU64,
    active_transfers: AtomicUsize,
    cancel_token: CancellationToken,
    tracker: TaskTracker,
    server_handles: Mutex<Vec<Handle<SocketAddr>>>,
    shutdown_reason: Mutex<Option<ShutdownReason>>,
    events: broadcast::Sender<ServerEvent>,
}

#[must_use = "dropping ActiveTransferGuard immediately ends transfer tracking"]
pub struct ActiveTransferGuard {
    inner: Arc<LifecycleInner>,
}

impl Drop for ActiveTransferGuard {
    fn drop(&mut self) {
        self.inner.active_transfers.fetch_sub(1, Ordering::AcqRel);
        let elapsed = elapsed_ms(self.inner.started_at);
        self.inner
            .last_activity_ms
            .store(elapsed, Ordering::Release);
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
                server_handles: Mutex::new(Vec::new()),
                shutdown_reason: Mutex::new(None),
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
        self.inner.server_handles.lock().push(handle);
    }

    pub fn touch_activity(&self) {
        let elapsed = elapsed_ms(self.inner.started_at);
        self.inner
            .last_activity_ms
            .store(elapsed, Ordering::Release);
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
        *self.inner.shutdown_reason.lock()
    }

    pub fn initiate_shutdown(&self, reason: ShutdownReason) -> bool {
        {
            let mut slot = self.inner.shutdown_reason.lock();
            if slot.is_some() {
                return false;
            }
            *slot = Some(reason);
        }

        let _ = self.inner.events.send(ServerEvent::SessionClosing {
            reason: reason.as_str().to_owned(),
            grace_ms: GRACEFUL_DRAIN_MS,
        });

        self.inner.cancel_token.cancel();

        let handles = self.inner.server_handles.lock().clone();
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
            let lifecycle = self.clone();
            let cancel = self.cancel_token();
            let poll_interval =
                (idle_duration / 4).clamp(Duration::from_millis(50), Duration::from_secs(1));
            self.inner.tracker.spawn(async move {
                let mut interval = tokio::time::interval(poll_interval);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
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

    pub async fn drain_and_cleanup(&self, drop_dir: Option<&Path>) {
        self.inner.tracker.close();
        let drain_timeout = Duration::from_millis(GRACEFUL_DRAIN_MS);
        if tokio::time::timeout(drain_timeout, self.inner.tracker.wait())
            .await
            .is_err()
        {
            tracing::warn!("graceful drain reached 5s ceiling; continuing cleanup");
        }

        if let Some(root) = drop_dir {
            let staging = root.join(".lanpipe-staging");
            if tokio::fs::try_exists(&staging).await.unwrap_or(false)
                && let Err(err) = tokio::fs::remove_dir_all(&staging).await
            {
                tracing::warn!(
                    path = %staging.display(),
                    error = %err,
                    "failed to remove staging directory during shutdown"
                );
            }
        }
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        let terminate = async {
            match signal(SignalKind::terminate()) {
                Ok(mut sig) => {
                    let _ = sig.recv().await;
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            () = ctrl_c => {}
            () = terminate => {}
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
