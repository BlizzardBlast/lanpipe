use std::collections::HashMap;
use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use dashmap::DashMap;
use futures_util::StreamExt;
use rand::TryRngCore;
use rand::rngs::OsRng;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::auth::AuthenticatedPeer;
use crate::cli::ConflictPolicy;
use crate::error::AppError;
use crate::lifecycle::{LifecycleCoordinator, ShutdownReason};
use crate::net::tty::{sanitize_terminal_label, write_stderr_line};
use crate::state::{AppState, ServerEvent};
use crate::transfer::path_guard::{
    MAX_SEGMENT_BYTES, STAGING_DIR_NAME, SanitizedRelPath, ensure_safe_parent_dirs,
    sanitize_relative_path, verify_no_symlink_escape,
};
use crate::transfer::registry::ReceivedFileRecord;

pub const TUS_VERSION: &str = "1.0.0";
pub const TUS_EXTENSIONS: &str = "creation,termination";
pub const UPLOAD_SESSION_TTL: Duration = Duration::from_secs(5 * 60);
pub const EVICTION_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
pub const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(250);
pub const MAX_ACTIVE_UPLOAD_SESSIONS: usize = 1024;
pub const MAX_RECEIVED_FILE_RECORDS: usize = 1000;
const UPLOAD_WRITE_BUFFER_SIZE: usize = 256 * 1024;
const UPLOAD_FLUSH_IDLE_TIMEOUT: Duration = Duration::from_millis(50);
const MAX_RENAME_ATTEMPTS: u32 = 10_000;

pub const HEADER_TUS_RESUMABLE: &str = "tus-resumable";
pub const HEADER_TUS_VERSION: &str = "tus-version";
pub const HEADER_TUS_EXTENSION: &str = "tus-extension";
pub const HEADER_TUS_MAX_SIZE: &str = "tus-max-size";
pub const HEADER_UPLOAD_LENGTH: &str = "upload-length";
pub const HEADER_UPLOAD_OFFSET: &str = "upload-offset";
pub const HEADER_UPLOAD_METADATA: &str = "upload-metadata";
pub const HEADER_LANPIPE_FINALIZED: &str = "x-lanpipe-finalized";
const TUS_PATCH_CONTENT_TYPE: &str = "application/offset+octet-stream";

const LENIENT_B64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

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
    pub write_lock: Mutex<()>,
    pub staging_path: PathBuf,
    last_activity_ms: AtomicU64,
}

impl UploadSession {
    fn touch(&self, started_at: Instant) {
        let elapsed = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_activity_ms.store(elapsed, Ordering::Release);
    }

    fn idle_duration(&self, started_at: Instant) -> Duration {
        let now_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last_ms = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }
}

struct UploadReservationGuard<'a> {
    uploads: &'a UploadManager,
    bytes: u64,
    slot_acquired: bool,
    committed: bool,
}

impl<'a> UploadReservationGuard<'a> {
    fn new(uploads: &'a UploadManager, bytes: u64) -> Self {
        Self {
            uploads,
            bytes,
            slot_acquired: false,
            committed: false,
        }
    }

    fn mark_slot_acquired(&mut self) {
        self.slot_acquired = true;
    }

    fn commit(&mut self) {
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
            if self.sessions.remove(&id).is_some() {
                self.release_session_slot();
                remove_staging_file_quietly(&session.staging_path).await;
                self.release_reservation(session.total_length);
                tracing::debug!(upload_id = %id, "evicted expired tus upload session");
            }
        }
    }

    fn get_session(&self, id: &str) -> Option<Arc<UploadSession>> {
        self.sessions.get(id).map(|entry| Arc::clone(entry.value()))
    }
}

/// `OPTIONS /api/uploads`
pub async fn tus_options(State(state): State<Arc<AppState>>) -> Result<Response, AppError> {
    let Some(ref uploads) = state.uploads else {
        return Err(AppError::NotFound(
            "Uploads are not enabled in this session.".to_owned(),
        ));
    };

    let mut resp = StatusCode::NO_CONTENT.into_response();
    let hdrs = resp.headers_mut();
    insert_static_header(hdrs, HEADER_TUS_VERSION, TUS_VERSION);
    insert_static_header(hdrs, HEADER_TUS_EXTENSION, TUS_EXTENSIONS);
    if let Ok(max_val) = HeaderValue::from_str(&uploads.remaining_quota_bytes().to_string()) {
        hdrs.insert(HeaderName::from_static(HEADER_TUS_MAX_SIZE), max_val);
    }
    Ok(resp)
}

/// `POST /api/uploads` (tus creation)
pub async fn tus_create(
    State(state): State<Arc<AppState>>,
    Extension(AuthenticatedPeer(peer)): Extension<AuthenticatedPeer>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(ref uploads) = state.uploads else {
        return Err(AppError::NotFound(
            "Uploads are not enabled in this session.".to_owned(),
        ));
    };

    if let Err(resp) = check_tus_resumable(&headers) {
        return Ok(resp);
    }

    let upload_length = parse_u64_header(&headers, HEADER_UPLOAD_LENGTH)?;
    let raw_rel_path = extract_target_path_from_metadata(&headers)?;
    let rel_path = sanitize_relative_path(&raw_rel_path)?;
    verify_no_symlink_escape(uploads.canonical_drop_root(), &rel_path).await?;

    if state.config.on_conflict == ConflictPolicy::Reject {
        let candidate = uploads.canonical_drop_root().join(rel_path.as_path());
        if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
            return Err(AppError::ConflictPolicyReject(format!(
                "File '{}' already exists and conflict policy is set to reject.",
                rel_path.as_str()
            )));
        }
    } else if state.config.on_conflict == ConflictPolicy::Overwrite {
        let candidate = uploads.canonical_drop_root().join(rel_path.as_path());
        if let Ok(meta) = tokio::fs::symlink_metadata(&candidate).await
            && meta.is_dir()
        {
            return Err(AppError::ConflictPolicyReject(format!(
                "Cannot overwrite existing directory '{}'.",
                rel_path.as_str()
            )));
        }
    }

    if !uploads.try_reserve(upload_length) {
        return Err(AppError::QuotaExceeded(format!(
            "Upload of {} bytes exceeds remaining session quota ({} bytes available).",
            upload_length,
            uploads.remaining_quota_bytes()
        )));
    }

    let mut reservation_guard = UploadReservationGuard::new(uploads, upload_length);
    if upload_length > 0 {
        if !uploads.try_acquire_session_slot() {
            return Err(AppError::QuotaExceeded(format!(
                "Maximum number of concurrent upload sessions ({MAX_ACTIVE_UPLOAD_SESSIONS}) reached."
            )));
        }
        reservation_guard.mark_slot_acquired();
    }

    tokio::fs::create_dir_all(uploads.staging_dir())
        .await
        .map_err(|err| map_io_write_error("failed to create upload staging directory", err))?;

    let upload_id = generate_upload_id()?;
    let staging_path = uploads.staging_dir().join(format!("{upload_id}.part"));

    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&staging_path)
        .await
        .map_err(|err| map_io_write_error("failed to create staging file", err))?;
    drop(file);

    let session = Arc::new(UploadSession {
        id: upload_id.clone(),
        target_rel_path: rel_path,
        total_length: upload_length,
        committed_offset: AtomicU64::new(0),
        write_lock: Mutex::new(()),
        staging_path: staging_path.clone(),
        last_activity_ms: AtomicU64::new(0),
    });
    session.touch(uploads.started_at);

    state.lifecycle.touch_activity();

    if upload_length == 0 {
        let _transfer_guard = state.lifecycle.begin_transfer();
        if let Err(err) = finalize_upload(&state, uploads, &session, &peer.peer_label).await {
            remove_staging_file_quietly(&staging_path).await;
            return Err(err);
        }
        reservation_guard.commit();

        let mut resp = StatusCode::CREATED.into_response();
        set_create_headers(resp.headers_mut(), &upload_id, true)?;
        return Ok(resp);
    }

    uploads.sessions.insert(upload_id.clone(), session);
    reservation_guard.commit();

    let mut resp = StatusCode::CREATED.into_response();
    set_create_headers(resp.headers_mut(), &upload_id, false)?;
    Ok(resp)
}

/// `HEAD /api/uploads/{id}`
pub async fn tus_head(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(ref uploads) = state.uploads else {
        return Err(AppError::NotFound(
            "Uploads are not enabled in this session.".to_owned(),
        ));
    };

    if let Err(resp) = check_tus_resumable(&headers) {
        return Ok(resp);
    }

    let Some(session) = uploads.get_session(&id) else {
        return Err(AppError::NotFound("Upload session not found.".to_owned()));
    };

    session.touch(uploads.started_at);
    state.lifecycle.touch_activity();

    let offset = session.committed_offset.load(Ordering::Acquire);
    let mut resp = StatusCode::OK.into_response();
    let hdrs = resp.headers_mut();
    insert_u64_header(hdrs, HEADER_UPLOAD_OFFSET, offset)?;
    insert_u64_header(hdrs, HEADER_UPLOAD_LENGTH, session.total_length)?;
    hdrs.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

/// `PATCH /api/uploads/{id}` (streaming chunk append)
pub async fn tus_patch(
    State(state): State<Arc<AppState>>,
    Extension(AuthenticatedPeer(peer)): Extension<AuthenticatedPeer>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, AppError> {
    let Some(ref uploads) = state.uploads else {
        return Err(AppError::NotFound(
            "Uploads are not enabled in this session.".to_owned(),
        ));
    };

    if let Err(resp) = check_tus_resumable(&headers) {
        return Ok(resp);
    }

    validate_patch_content_type(&headers)?;
    let expected_offset = parse_u64_header(&headers, HEADER_UPLOAD_OFFSET)?;

    let Some(session) = uploads.get_session(&id) else {
        return Err(AppError::NotFound("Upload session not found.".to_owned()));
    };

    let _write_guard = session.write_lock.lock().await;
    if !uploads.sessions.contains_key(&id) {
        return Err(AppError::NotFound("Upload session not found.".to_owned()));
    }

    let mut current_offset = session.committed_offset.load(Ordering::Acquire);
    if expected_offset != current_offset {
        return Err(AppError::OffsetMismatch(format!(
            "Upload-Offset {expected_offset} does not match committed offset {current_offset}."
        )));
    }

    if let Some(cl_val) = headers.get(header::CONTENT_LENGTH) {
        let cl_str = cl_val
            .to_str()
            .map_err(|_| AppError::BadRequest("Invalid Content-Length header.".to_owned()))?;
        let cl: u64 = cl_str
            .trim()
            .parse()
            .map_err(|_| AppError::BadRequest("Invalid Content-Length header.".to_owned()))?;
        if current_offset
            .checked_add(cl)
            .is_none_or(|end| end > session.total_length)
        {
            return Err(AppError::PayloadTooLarge(
                "PATCH Content-Length exceeds declared Upload-Length.".to_owned(),
            ));
        }
    }

    let _permit = Arc::clone(&state.transfer_permits)
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("transfer semaphore closed".to_owned()))?;
    let _transfer_guard = state.lifecycle.begin_transfer();

    let mut file = OpenOptions::new()
        .write(true)
        .open(&session.staging_path)
        .await
        .map_err(|err| map_io_write_error("failed to open staging file for upload", err))?;

    file.seek(SeekFrom::Start(current_offset))
        .await
        .map_err(|err| map_io_write_error("failed to seek staging file", err))?;

    let mut pending: Vec<u8> = Vec::with_capacity(UPLOAD_WRITE_BUFFER_SIZE);
    let mut data_stream = body.into_data_stream();
    let mut last_progress_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;
    let display_name = sanitize_terminal_label(session.target_rel_path.as_str());

    async fn flush_pending(
        file: &mut tokio::fs::File,
        pending: &mut Vec<u8>,
        current_offset: &mut u64,
        committed_offset: &AtomicU64,
    ) -> Result<(), AppError> {
        if pending.is_empty() {
            return Ok(());
        }
        file.write_all(pending)
            .await
            .map_err(|err| map_io_write_error("failed to write upload chunk", err))?;
        *current_offset = current_offset.saturating_add(pending.len() as u64);
        pending.clear();
        committed_offset.store(*current_offset, Ordering::Release);
        Ok(())
    }

    loop {
        let next_item = if pending.is_empty() {
            data_stream.next().await
        } else {
            match tokio::time::timeout(UPLOAD_FLUSH_IDLE_TIMEOUT, data_stream.next()).await {
                Ok(item) => item,
                Err(_) => {
                    if let Err(err) = flush_pending(
                        &mut file,
                        &mut pending,
                        &mut current_offset,
                        &session.committed_offset,
                    )
                    .await
                    {
                        drop(file);
                        return Err(err);
                    }
                    continue;
                }
            }
        };

        let Some(chunk_res) = next_item else {
            break;
        };

        let chunk = match chunk_res {
            Ok(bytes) => bytes,
            Err(err) => {
                let _ = flush_pending(
                    &mut file,
                    &mut pending,
                    &mut current_offset,
                    &session.committed_offset,
                )
                .await;
                let _ = file.flush().await;
                drop(file);
                return Err(AppError::BadRequest(format!(
                    "Upload body stream interrupted: {err}"
                )));
            }
        };

        if chunk.is_empty() {
            continue;
        }

        let Some(total_after_chunk) = current_offset
            .checked_add(pending.len() as u64)
            .and_then(|off| off.checked_add(chunk.len() as u64))
        else {
            drop(file);
            return Err(AppError::PayloadTooLarge(
                "Upload chunk causes offset overflow.".to_owned(),
            ));
        };
        if total_after_chunk > session.total_length {
            drop(file);
            return Err(AppError::PayloadTooLarge(
                "Uploaded bytes exceed declared Upload-Length.".to_owned(),
            ));
        }

        if pending.len() + chunk.len() <= UPLOAD_WRITE_BUFFER_SIZE {
            pending.extend_from_slice(&chunk);
        } else {
            if let Err(err) = flush_pending(
                &mut file,
                &mut pending,
                &mut current_offset,
                &session.committed_offset,
            )
            .await
            {
                drop(file);
                return Err(err);
            }
            if chunk.len() >= UPLOAD_WRITE_BUFFER_SIZE {
                if let Err(err) = file.write_all(&chunk).await {
                    drop(file);
                    return Err(map_io_write_error("failed to write upload chunk", err));
                }
                current_offset = current_offset.saturating_add(chunk.len() as u64);
                session
                    .committed_offset
                    .store(current_offset, Ordering::Release);
            } else {
                pending.extend_from_slice(&chunk);
            }
        }

        session.touch(uploads.started_at);
        state.lifecycle.touch_activity();

        if pending.len() >= UPLOAD_WRITE_BUFFER_SIZE
            && let Err(err) = flush_pending(
                &mut file,
                &mut pending,
                &mut current_offset,
                &session.committed_offset,
            )
            .await
        {
            drop(file);
            return Err(err);
        }

        if !state.config.quiet
            && !crate::tui::is_tui_active()
            && last_progress_emit.elapsed() >= PROGRESS_EMIT_INTERVAL
        {
            last_progress_emit = Instant::now();
            emit_upload_progress_stderr(
                &display_name,
                current_offset.saturating_add(pending.len() as u64),
                session.total_length,
            );
        }
    }

    if let Err(err) = flush_pending(
        &mut file,
        &mut pending,
        &mut current_offset,
        &session.committed_offset,
    )
    .await
    {
        drop(file);
        return Err(err);
    }

    if let Err(err) = file.flush().await {
        drop(file);
        return Err(map_io_write_error("failed to flush upload chunks", err));
    }

    if current_offset == session.total_length {
        if let Err(err) = file.sync_data().await {
            drop(file);
            return Err(map_io_write_error("failed to sync upload data", err));
        }
        // Close handle before atomic rename (mandatory on Windows).
        drop(file);

        finalize_upload(&state, uploads, &session, &peer.peer_label).await?;
    } else {
        drop(file);
    }

    let mut resp = StatusCode::NO_CONTENT.into_response();
    insert_u64_header(resp.headers_mut(), HEADER_UPLOAD_OFFSET, current_offset)?;
    Ok(resp)
}

/// `DELETE /api/uploads/{id}` (tus termination)
pub async fn tus_delete(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Some(ref uploads) = state.uploads else {
        return Err(AppError::NotFound(
            "Uploads are not enabled in this session.".to_owned(),
        ));
    };

    if let Err(resp) = check_tus_resumable(&headers) {
        return Ok(resp);
    }

    let Some(session) = uploads.get_session(&id) else {
        return Err(AppError::NotFound("Upload session not found.".to_owned()));
    };

    let _write_guard = session.write_lock.lock().await;
    if uploads.sessions.remove(&id).is_some() {
        uploads.release_session_slot();
        remove_staging_file_quietly(&session.staging_path).await;
        uploads.release_reservation(session.total_length);
        state.lifecycle.touch_activity();
    }

    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn finalize_upload(
    state: &AppState,
    uploads: &UploadManager,
    session: &UploadSession,
    peer_label: &str,
) -> Result<(), AppError> {
    let _finalize_guard = uploads.finalize_lock.lock().await;

    let outcome = finalize_upload_inner(state, uploads, session, peer_label).await;
    if let Err(ref err) = outcome {
        // Clean up rejected/escaped staging state and reclaim quota so retries remain accurate.
        if matches!(
            err,
            AppError::ConflictPolicyReject(_) | AppError::BadPath(_)
        ) {
            if uploads.sessions.remove(&session.id).is_some() {
                uploads.release_session_slot();
            }
            remove_staging_file_quietly(&session.staging_path).await;
            uploads.release_reservation(session.total_length);
        }
    }
    outcome
}

async fn finalize_upload_inner(
    state: &AppState,
    uploads: &UploadManager,
    session: &UploadSession,
    peer_label: &str,
) -> Result<(), AppError> {
    verify_no_symlink_escape(uploads.canonical_drop_root(), &session.target_rel_path).await?;
    let parent_dir =
        ensure_safe_parent_dirs(uploads.canonical_drop_root(), &session.target_rel_path).await?;

    let final_path = resolve_conflict_path(
        uploads.canonical_drop_root(),
        &parent_dir,
        &session.target_rel_path,
        state.config.on_conflict,
    )
    .await?;

    tokio::fs::rename(&session.staging_path, &final_path)
        .await
        .map_err(|err| map_io_write_error("failed to finalize uploaded file", err))?;

    if uploads.sessions.remove(&session.id).is_some() {
        uploads.release_session_slot();
    }

    let rel_display = final_path
        .strip_prefix(uploads.canonical_drop_root())
        .ok()
        .map(|rel| {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_else(|| session.target_rel_path.as_str().to_owned());

    let name = final_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| session.target_rel_path.file_name().to_owned());

    let completed_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned());

    let received_id = state
        .resources
        .register_received_file(final_path.clone(), name.clone(), session.total_length)
        .ok();

    let record = ReceivedFileRecord {
        id: received_id,
        name,
        rel_path: rel_display.clone(),
        size: session.total_length,
        uploaded_by: peer_label.to_owned(),
        completed_at,
    };

    {
        let mut received = state.received_files.write();
        push_received_file_bounded(&mut received, record.clone(), MAX_RECEIVED_FILE_RECORDS);
    }
    let _ = state
        .events
        .send(ServerEvent::FilesUpdated { received: record });

    if !state.config.quiet && !crate::tui::is_tui_active() {
        let safe_rel = sanitize_terminal_label(&rel_display);
        let safe_peer = sanitize_terminal_label(peer_label);
        emit_upload_complete_stderr(&safe_rel, session.total_length, &safe_peer);
    }

    if state.config.once {
        state
            .lifecycle
            .initiate_shutdown(ShutdownReason::OnceComplete);
    }

    Ok(())
}

async fn resolve_conflict_path(
    canonical_drop_root: &Path,
    parent_dir: &Path,
    rel: &SanitizedRelPath,
    policy: ConflictPolicy,
) -> Result<PathBuf, AppError> {
    let file_name = rel.file_name();
    let initial_candidate = parent_dir.join(file_name);

    match policy {
        ConflictPolicy::Reject => {
            if tokio::fs::try_exists(&initial_candidate)
                .await
                .unwrap_or(false)
            {
                return Err(AppError::ConflictPolicyReject(format!(
                    "File '{}' already exists and conflict policy is set to reject.",
                    rel.as_str()
                )));
            }
            Ok(initial_candidate)
        }
        ConflictPolicy::Overwrite => match tokio::fs::symlink_metadata(&initial_candidate).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AppError::BadPath(
                        "Upload destination is a symbolic link.".to_owned(),
                    ));
                }
                if meta.is_dir() {
                    return Err(AppError::ConflictPolicyReject(format!(
                        "Cannot overwrite existing directory '{}'.",
                        rel.as_str()
                    )));
                }
                let canonical =
                    tokio::fs::canonicalize(&initial_candidate)
                        .await
                        .map_err(|err| {
                            AppError::BadPath(format!("Failed to verify destination path: {err}"))
                        })?;
                if !canonical.starts_with(canonical_drop_root) {
                    return Err(AppError::BadPath(
                        "Upload destination escapes the drop directory.".to_owned(),
                    ));
                }
                Ok(initial_candidate)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(initial_candidate),
            Err(err) => Err(AppError::Internal(format!(
                "failed to inspect destination metadata: {err}"
            ))),
        },
        ConflictPolicy::Rename => {
            if !tokio::fs::try_exists(&initial_candidate)
                .await
                .unwrap_or(false)
            {
                // Also verify a dangling symlink isn't sitting at initial_candidate.
                if tokio::fs::symlink_metadata(&initial_candidate)
                    .await
                    .is_err()
                {
                    return Ok(initial_candidate);
                }
            }

            for index in 1..=MAX_RENAME_ATTEMPTS {
                let candidate_name = format_rename_candidate(file_name, index);
                let candidate_path = parent_dir.join(&candidate_name);
                if tokio::fs::symlink_metadata(&candidate_path).await.is_err() {
                    return Ok(candidate_path);
                }
            }

            Err(AppError::ConflictPolicyReject(format!(
                "Exhausted rename attempts for '{}'.",
                rel.as_str()
            )))
        }
    }
}

/// Appends a received-file record while enforcing a FIFO upper bound (`MAX_RECEIVED_FILE_RECORDS`).
pub fn push_received_file_bounded(
    records: &mut Vec<ReceivedFileRecord>,
    record: ReceivedFileRecord,
    max_records: usize,
) {
    if max_records == 0 {
        return;
    }
    if records.len() >= max_records {
        let drop_count = records.len() - max_records + 1;
        records.drain(0..drop_count);
    }
    records.push(record);
}

/// Formats `name` with ` (index)` inserted before the extension (preserving dotfiles)
/// while guaranteeing the output stays within `MAX_SEGMENT_BYTES`.
#[must_use]
pub fn format_rename_candidate(name: &str, index: u32) -> String {
    let suffix = format!(" ({index})");
    let (stem, ext) = split_stem_and_extension(name);
    if suffix.len() + ext.len() < MAX_SEGMENT_BYTES {
        let max_stem_bytes = MAX_SEGMENT_BYTES - suffix.len() - ext.len();
        let truncated_stem = truncate_utf8_prefix(stem, max_stem_bytes);
        return format!("{truncated_stem}{suffix}{ext}");
    }

    let max_stem = stem
        .len()
        .min(MAX_SEGMENT_BYTES.saturating_sub(suffix.len() + 2).min(32));
    let stem_prefix = truncate_utf8_prefix(stem, max_stem);
    let remaining = MAX_SEGMENT_BYTES.saturating_sub(stem_prefix.len() + suffix.len());
    let ext_prefix = truncate_utf8_prefix(ext, remaining).trim_end_matches([' ', '.']);
    if ext_prefix.is_empty() {
        let fallback_budget = MAX_SEGMENT_BYTES.saturating_sub(suffix.len());
        let base = truncate_utf8_prefix(name, fallback_budget).trim_end_matches([' ', '.']);
        format!("{base}{suffix}")
    } else {
        format!("{stem_prefix}{suffix}{ext_prefix}")
    }
}

fn split_stem_and_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        // Treat leading dotfiles (e.g. `.env`, `.gitignore`) as extensionless.
        Some(dot_idx) if dot_idx > 0 => (&name[..dot_idx], &name[dot_idx..]),
        _ => (name, ""),
    }
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn check_tus_resumable(headers: &HeaderMap) -> Result<(), Response> {
    let valid = headers
        .get(HEADER_TUS_RESUMABLE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == TUS_VERSION);
    if valid {
        return Ok(());
    }

    let mut resp =
        AppError::PreconditionFailed("Missing or unsupported Tus-Resumable header.".to_owned())
            .into_response();
    insert_static_header(resp.headers_mut(), HEADER_TUS_VERSION, TUS_VERSION);
    Err(resp)
}

fn validate_patch_content_type(headers: &HeaderMap) -> Result<(), AppError> {
    let Some(raw) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return Err(AppError::UnsupportedMediaType(
            "PATCH requires Content-Type: application/offset+octet-stream.".to_owned(),
        ));
    };

    let media_type = raw.split(';').next().unwrap_or("").trim();
    if !media_type.eq_ignore_ascii_case(TUS_PATCH_CONTENT_TYPE) {
        return Err(AppError::UnsupportedMediaType(format!(
            "Unsupported Content-Type '{media_type}'; expected application/offset+octet-stream."
        )));
    }
    Ok(())
}

fn parse_u64_header(headers: &HeaderMap, name: &str) -> Result<u64, AppError> {
    let Some(raw) = headers.get(name).and_then(|v| v.to_str().ok()) else {
        return Err(AppError::BadRequest(format!(
            "Missing required header '{name}'."
        )));
    };
    raw.trim()
        .parse::<u64>()
        .map_err(|_| AppError::BadRequest(format!("Invalid integer in header '{name}'.")))
}

/// Parses `tus` v1.0.0 `Upload-Metadata` (`key <b64>,key2 <b64>`).
pub fn parse_upload_metadata(raw: &str) -> Result<HashMap<String, String>, AppError> {
    let mut map = HashMap::new();
    for pair in raw.split(',') {
        let trimmed = pair.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, ' ');
        let key = parts.next().unwrap_or("").trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii() && !c.is_ascii_whitespace() && c != ',')
        {
            return Err(AppError::BadRequest(
                "Malformed key in Upload-Metadata header.".to_owned(),
            ));
        }

        let value = match parts.next() {
            Some(b64_raw) => {
                let b64 = b64_raw.trim();
                let decoded = LENIENT_B64.decode(b64.as_bytes()).map_err(|_| {
                    AppError::BadRequest(format!("Invalid base64 value for metadata key '{key}'."))
                })?;
                String::from_utf8(decoded).map_err(|_| {
                    AppError::BadRequest(format!("Metadata key '{key}' value is not valid UTF-8."))
                })?
            }
            None => String::new(),
        };

        map.insert(key.to_owned(), value);
    }
    Ok(map)
}

fn extract_target_path_from_metadata(headers: &HeaderMap) -> Result<String, AppError> {
    let Some(raw) = headers
        .get(HEADER_UPLOAD_METADATA)
        .and_then(|v| v.to_str().ok())
    else {
        return Err(AppError::BadPath(
            "Missing Upload-Metadata header (filename or relativePath required).".to_owned(),
        ));
    };

    let meta = parse_upload_metadata(raw)?;
    if let Some(rel) = meta.get("relativePath").filter(|v| !v.is_empty()) {
        return Ok(rel.clone());
    }
    if let Some(name) = meta.get("filename").filter(|v| !v.is_empty()) {
        return Ok(name.clone());
    }

    Err(AppError::BadPath(
        "Upload-Metadata must include a non-empty filename or relativePath.".to_owned(),
    ))
}

fn generate_upload_id() -> Result<String, AppError> {
    let mut bytes = [0u8; 16];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|err| AppError::Internal(format!("OS CSPRNG failure: {err}")))?;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

fn set_create_headers(
    headers: &mut HeaderMap,
    upload_id: &str,
    finalized: bool,
) -> Result<(), AppError> {
    let location = format!("/api/uploads/{upload_id}");
    let loc_val = HeaderValue::from_str(&location)
        .map_err(|err| AppError::Internal(format!("invalid Location header: {err}")))?;
    headers.insert(header::LOCATION, loc_val);
    insert_static_header(headers, HEADER_UPLOAD_OFFSET, "0");
    if finalized {
        insert_static_header(headers, HEADER_LANPIPE_FINALIZED, "true");
    }
    Ok(())
}

fn insert_static_header(headers: &mut HeaderMap, name: &'static str, value: &'static str) {
    headers.insert(
        HeaderName::from_static(name),
        HeaderValue::from_static(value),
    );
}

fn insert_u64_header(
    headers: &mut HeaderMap,
    name: &'static str,
    value: u64,
) -> Result<(), AppError> {
    let val = HeaderValue::from_str(&value.to_string())
        .map_err(|err| AppError::Internal(format!("invalid {name} header value: {err}")))?;
    headers.insert(HeaderName::from_static(name), val);
    Ok(())
}

async fn remove_staging_file_quietly(path: &Path) {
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

fn map_io_write_error(context: &str, err: io::Error) -> AppError {
    if is_disk_full_error(&err) {
        AppError::InsufficientStorage(format!("{context}: insufficient disk space."))
    } else {
        AppError::Internal(format!("{context}: {err}"))
    }
}

fn is_disk_full_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::StorageFull {
        return true;
    }
    // Unix ENOSPC = 28; Windows ERROR_DISK_FULL = 112.
    matches!(err.raw_os_error(), Some(28 | 112))
}

fn emit_upload_progress_stderr(name: &str, committed: u64, total: u64) {
    let pct = committed
        .saturating_mul(100)
        .checked_div(total)
        .unwrap_or(100);
    write_stderr_line(&format!(
        "Uploading {name}: {pct}% ({committed}/{total} bytes)"
    ));
}

fn emit_upload_complete_stderr(rel_path: &str, total: u64, peer_label: &str) {
    write_stderr_line(&format!(
        "Received {rel_path} ({total} bytes) from {peer_label}"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tus_upload_metadata_including_utf8_and_unpadded_b64() {
        let b64_name = LENIENT_B64.encode("café report.pdf".as_bytes());
        let b64_rel = base64::engine::general_purpose::STANDARD_NO_PAD
            .encode("photos/2026/café report.pdf".as_bytes());
        let header = format!("filename {b64_name}, relativePath {b64_rel}, flagKey");

        let parsed = parse_upload_metadata(&header).unwrap();
        assert_eq!(parsed.get("filename").unwrap(), "café report.pdf");
        assert_eq!(
            parsed.get("relativePath").unwrap(),
            "photos/2026/café report.pdf"
        );
        assert_eq!(parsed.get("flagKey").unwrap(), "");
    }

    #[test]
    fn rejects_malformed_upload_metadata() {
        assert!(parse_upload_metadata("filename not_valid_b64!!!").is_err());
        let invalid_utf8 = LENIENT_B64.encode([0xff, 0xfe]);
        assert!(parse_upload_metadata(&format!("filename {invalid_utf8}")).is_err());
    }

    #[test]
    fn formats_rename_candidates_preserving_extensions_dotfiles_and_length() {
        assert_eq!(format_rename_candidate("notes.txt", 1), "notes (1).txt");
        assert_eq!(format_rename_candidate("notes.txt", 2), "notes (2).txt");
        assert_eq!(format_rename_candidate("README", 1), "README (1)");
        assert_eq!(format_rename_candidate(".env", 1), ".env (1)");
        assert_eq!(
            format_rename_candidate("archive.tar.gz", 3),
            "archive.tar (3).gz"
        );

        let long_stem = "é".repeat(130);
        let long_name = format!("{long_stem}.bin");
        let candidate = format_rename_candidate(&long_name, 12);
        assert!(candidate.len() <= MAX_SEGMENT_BYTES);
        assert!(candidate.ends_with(" (12).bin"));
        assert!(sanitize_relative_path(&candidate).is_ok());

        // Long extension exceeding MAX_SEGMENT_BYTES - suffix.len() (CR-P2-003)
        let long_ext_name = format!("a.{}", "x".repeat(253));
        assert_eq!(long_ext_name.len(), MAX_SEGMENT_BYTES);
        let c1 = format_rename_candidate(&long_ext_name, 1);
        assert!(c1.len() <= MAX_SEGMENT_BYTES);
        assert!(c1.starts_with("a (1)."));
        assert!(sanitize_relative_path(&c1).is_ok());

        let long_utf8_ext_name = format!("a.{}", "é".repeat(126));
        assert!(long_utf8_ext_name.len() <= MAX_SEGMENT_BYTES);
        let c10 = format_rename_candidate(&long_utf8_ext_name, 10);
        assert!(c10.len() <= MAX_SEGMENT_BYTES);
        assert!(sanitize_relative_path(&c10).is_ok());
    }

    #[test]
    fn session_slot_and_received_records_bounds_are_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = UploadManager::new(dir.path(), 100_000).unwrap();

        assert!(mgr.try_acquire_session_slot_with_cap(2));
        assert!(mgr.try_acquire_session_slot_with_cap(2));
        assert!(!mgr.try_acquire_session_slot_with_cap(2));
        mgr.release_session_slot();
        assert!(mgr.try_acquire_session_slot_with_cap(2));

        let mut records = Vec::new();
        for i in 0..5 {
            push_received_file_bounded(
                &mut records,
                ReceivedFileRecord {
                    id: None,
                    name: format!("f{i}.txt"),
                    rel_path: format!("f{i}.txt"),
                    size: i,
                    uploaded_by: "Peer".to_owned(),
                    completed_at: "2026-12-18T00:00:00Z".to_owned(),
                },
                3,
            );
        }
        assert_eq!(records.len(), 3);
        assert_eq!(
            records.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            vec!["f2.txt", "f3.txt", "f4.txt"]
        );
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
