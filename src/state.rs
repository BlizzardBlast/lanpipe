use std::sync::Arc;

use parking_lot::RwLock;
use serde::Serialize;
use tokio::io::AsyncWrite;
use tokio::sync::{Semaphore, broadcast};
use uuid::Uuid;

use crate::auth::{AuthService, JoinFailureLimiter, OriginPolicy};
use crate::cli::SessionConfig;
use crate::lifecycle::LifecycleCoordinator;
use crate::net::interfaces::NetworkState;
use crate::pipe::PipeHub;
use crate::scratchpad::{ScratchItem, ScratchpadStore};
use crate::transfer::{ReceivedFileRecord, RecvGate, ResourceRegistry, UploadManager};

pub const MAX_CONCURRENT_TRANSFERS: usize = 8;
pub const MAX_CONCURRENT_DOWNLOADS: usize = 8;
pub const MAX_CONCURRENT_WS_CONNECTIONS: usize = 64;
pub const MAX_CONCURRENT_WS_SYNCS: usize = 4;
pub const EVENTS_CHANNEL_CAPACITY: usize = 256;

#[derive(Debug, Clone, Serialize)]
pub struct ProxyStatus {
    pub name: String,
    #[serde(skip_serializing)]
    pub upstream_host: String,
    pub upstream_port: u16,
    pub lan_port: u16,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum ServerEvent {
    ScratchpadAdded {
        item: ScratchItem,
    },
    ScratchpadDeleted {
        id: String,
    },
    FilesUpdated {
        received: ReceivedFileRecord,
    },
    SessionClosing {
        reason: String,
        grace_ms: u64,
    },
    ProxyHealth {
        name: String,
        lan_port: u16,
        online: bool,
    },
}

pub struct AppState {
    pub session_id: Uuid,
    pub config: SessionConfig,
    pub auth: AuthService,
    pub network: NetworkState,
    pub origin_policy: OriginPolicy,
    pub resources: ResourceRegistry,
    pub uploads: Option<Arc<UploadManager>>,
    pub pipe: Option<Arc<PipeHub>>,
    pub recv: Option<Arc<RecvGate>>,
    pub received_files: RwLock<Vec<ReceivedFileRecord>>,
    pub scratchpad: Option<ScratchpadStore>,
    pub proxies: RwLock<Vec<ProxyStatus>>,
    pub events: broadcast::Sender<ServerEvent>,
    pub transfer_permits: Arc<Semaphore>,
    pub download_permits: Arc<Semaphore>,
    pub ws_permits: Arc<Semaphore>,
    pub ws_sync_permits: Arc<Semaphore>,
    pub join_limiter: JoinFailureLimiter,
    pub lifecycle: LifecycleCoordinator,
}

impl AppState {
    pub fn new(config: SessionConfig) -> Result<Arc<Self>, std::io::Error> {
        let recv = config
            .capabilities
            .recv
            .then(|| Arc::new(RecvGate::new_stdout()));
        Self::build(config, recv)
    }

    /// Constructs `AppState` with a custom async writer for `lanpipe recv` (for in-process tests).
    pub fn with_recv_writer<W: AsyncWrite + Unpin + Send + 'static>(
        config: SessionConfig,
        writer: W,
    ) -> Result<Arc<Self>, std::io::Error> {
        let recv = config
            .capabilities
            .recv
            .then(|| Arc::new(RecvGate::with_writer(writer)));
        Self::build(config, recv)
    }

    fn build(
        config: SessionConfig,
        recv: Option<Arc<RecvGate>>,
    ) -> Result<Arc<Self>, std::io::Error> {
        let auth = AuthService::generate()?;
        let network = NetworkState::discover(config.bind_ip);
        let origin_policy = OriginPolicy::new(config.tls, network.allowed_hosts().to_vec());
        let resources = ResourceRegistry::from_paths(&config.send_paths)?;
        let uploads = config
            .drop_dir
            .as_deref()
            .map(|dir| UploadManager::new(dir, config.max_upload_bytes))
            .transpose()?
            .map(Arc::new);
        let pipe = config.capabilities.pipe_out.then(|| {
            Arc::new(PipeHub::new(
                config.pipe_buffer_lines,
                config.pipe_buffer_bytes,
            ))
        });
        let scratchpad = config.capabilities.scratchpad.then(ScratchpadStore::new);
        let (events, _) = broadcast::channel(EVENTS_CHANNEL_CAPACITY);
        let lifecycle = LifecycleCoordinator::new(events.clone());

        Ok(Arc::new(Self {
            session_id: Uuid::now_v7(),
            config,
            auth,
            network,
            origin_policy,
            resources,
            uploads,
            pipe,
            recv,
            received_files: RwLock::new(Vec::new()),
            scratchpad,
            proxies: RwLock::new(Vec::new()),
            events,
            transfer_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_TRANSFERS)),
            download_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS)),
            ws_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_WS_CONNECTIONS)),
            ws_sync_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_WS_SYNCS)),
            join_limiter: JoinFailureLimiter::default(),
            lifecycle,
        }))
    }

    pub fn register_bound_port(&self, port: u16) {
        self.origin_policy.register_bound_port(port);
    }

    pub fn set_mdns_host(&self, host: Option<String>) {
        self.origin_policy.set_mdns_host(host);
    }

    #[must_use]
    pub fn remaining_upload_bytes(&self) -> u64 {
        self.uploads
            .as_ref()
            .map_or(self.config.max_upload_bytes, |u| u.remaining_quota_bytes())
    }

    /// Strict RFC 6454 Origin verification (`SEC-4`).
    #[must_use]
    pub fn is_origin_allowed(&self, origin: &str) -> bool {
        self.origin_policy.is_allowed(origin)
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::Cli;

    #[test]
    fn app_state_wires_origin_policy_from_network_state() {
        let cli = Cli::try_parse_from(["lanpipe", "--bind", "127.0.0.1"]).unwrap();
        let cfg = cli.resolve_config(true).unwrap();
        let state = AppState::new(cfg).unwrap();
        state.register_bound_port(49152);

        assert!(state.is_origin_allowed("http://127.0.0.1:49152"));
        assert!(state.is_origin_allowed("http://localhost:49152"));
        assert!(!state.is_origin_allowed("https://evil.example"));
    }
}
