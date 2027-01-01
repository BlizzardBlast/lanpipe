use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use async_zip::tokio::write::ZipFileWriter;
use async_zip::{
    AttributeCompatibility, Compression, ZipDateTime, ZipDateTimeBuilder, ZipEntryBuilder,
    ZipString,
};
use axum::body::Body;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::Stream;
use time::OffsetDateTime;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::error::AppError;
use crate::lifecycle::{LifecycleCoordinator, ShutdownReason};
use crate::state::AppState;
use crate::transfer::download::{STREAM_CHUNK_SIZE, content_disposition_attachment};
use crate::transfer::path_guard::{STAGING_DIR_NAME, is_symlink_or_junction};
use crate::transfer::registry::{MAX_DIR_WALK_DEPTH, ResourceEntry, target_enters_staging_dir};

const ZIP_CHANNEL_CAPACITY: usize = 4;
const ZIP_NON64_MAX_BYTES: u64 = 3_500_000_000;
const ZIP_NON64_MAX_FILES: u64 = 60_000;
const ZIP32_MAX_ENTRIES: u64 = (u16::MAX - 1) as u64;
// Leave 64 KiB headroom for EOCD and async_zip extra fields across large archives.
const ZIP32_MAX_BYTES: u64 = (u32::MAX as u64).saturating_sub(64 * 1024);

const ZIP_ABORT_NONE: u8 = 0;
const ZIP_ABORT_TIMEOUT: u8 = 1;
const ZIP_ABORT_LIMIT: u8 = 2;
const ZIP_ABORT_IO: u8 = 3;

/// AsyncWrite adapter forwarding bounded byte chunks into a Tokio `mpsc` channel.
/// Allows errors/timeouts to be sent as `Err(io::Error)` so Hyper aborts instead of
/// sending a clean truncated chunked-encoding EOF.
struct ChannelAsyncWriter {
    pending_send: Option<tokio_util::sync::PollSender<Result<Bytes, io::Error>>>,
}

impl ChannelAsyncWriter {
    fn new(tx: mpsc::Sender<Result<Bytes, io::Error>>) -> Self {
        Self {
            pending_send: Some(tokio_util::sync::PollSender::new(tx)),
        }
    }
}

impl AsyncWrite for ChannelAsyncWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let Some(ref mut sender) = self.pending_send else {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "zip response stream closed",
            )));
        };
        match sender.poll_reserve(cx) {
            Poll::Ready(Ok(())) => {
                let chunk = Bytes::copy_from_slice(buf);
                if sender.send_item(Ok(chunk)).is_err() {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "zip response stream closed",
                    )));
                }
                Poll::Ready(Ok(buf.len()))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "zip response stream closed",
            ))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.pending_send.take();
        Poll::Ready(Ok(()))
    }
}

struct GuardedZipStream {
    rx: mpsc::Receiver<Result<Bytes, io::Error>>,
    aborted: Arc<AtomicU8>,
    lifecycle: LifecycleCoordinator,
    trigger_once_on_eof: bool,
    completed: bool,
    failed: bool,
}

fn zip_abort_to_io_error(code: u8) -> io::Error {
    match code {
        ZIP_ABORT_TIMEOUT => io::Error::new(io::ErrorKind::TimedOut, "streaming ZIP aborted"),
        ZIP_ABORT_LIMIT => io::Error::new(
            io::ErrorKind::InvalidData,
            "shared directory grew past ZIP32 limit; retry download",
        ),
        _ => io::Error::other("streaming ZIP aborted"),
    }
}

impl Stream for GuardedZipStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                this.lifecycle.touch_activity();
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(err))) => {
                this.failed = true;
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(None) => {
                let code = this.aborted.load(Ordering::Acquire);
                if code != ZIP_ABORT_NONE && !this.failed {
                    this.failed = true;
                    return Poll::Ready(Some(Err(zip_abort_to_io_error(code))));
                }
                if !this.completed && !this.failed {
                    this.completed = true;
                    if this.trigger_once_on_eof {
                        this.lifecycle
                            .initiate_shutdown(ShutdownReason::OnceComplete);
                    }
                }
                Poll::Ready(None)
            }
            Poll::Pending => {
                let code = this.aborted.load(Ordering::Acquire);
                if code != ZIP_ABORT_NONE {
                    this.failed = true;
                    Poll::Ready(Some(Err(zip_abort_to_io_error(code))))
                } else {
                    Poll::Pending
                }
            }
        }
    }
}

/// Streams a shared directory as an on-the-fly ZIP archive with O(1) memory (`FR-3.3`, `NFR-1`).
pub async fn serve_directory_zip(
    state: &Arc<AppState>,
    entry: &ResourceEntry,
    method: &Method,
) -> Result<Response, AppError> {
    let metadata = tokio::fs::metadata(&entry.canonical_path)
        .await
        .map_err(|_| AppError::NotFound("Shared directory is no longer accessible.".to_owned()))?;
    if !metadata.is_dir() {
        return Err(AppError::NotFound(
            "Shared directory is no longer accessible.".to_owned(),
        ));
    }

    let zip_name = format!("{}.zip", entry.name);
    let disposition = content_disposition_attachment(&zip_name);

    if *method == Method::HEAD {
        let mut resp = StatusCode::OK.into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/zip"),
        );
        resp.headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition);
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(resp);
    }

    let permit = Arc::clone(&state.download_permits)
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("download semaphore closed".to_owned()))?;
    let transfer_guard = state.lifecycle.begin_transfer();

    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(ZIP_CHANNEL_CAPACITY);
    let aborted = Arc::new(AtomicU8::new(ZIP_ABORT_NONE));
    let producer_aborted = Arc::clone(&aborted);
    let writer =
        tokio::io::BufWriter::with_capacity(STREAM_CHUNK_SIZE, ChannelAsyncWriter::new(tx.clone()));
    let canonical_root = entry.canonical_path.clone();
    let lifecycle = state.lifecycle.clone();
    let stall_timeout = state.config.body_read_timeout;
    let force_zip64 = Arc::clone(&entry.force_zip64);
    // Prefer non-ZIP64 mode when comfortably under 4 GiB / 65535 entries so `async_zip 0.0.19`
    // emits spec-compliant 16-byte Data Descriptors (not `0xFFFFFFFF` sizes) for streaming extractors.
    let use_zip64 = force_zip64.load(Ordering::Acquire)
        || entry.total_bytes.is_none_or(|b| b >= ZIP_NON64_MAX_BYTES)
        || entry.item_count.is_none_or(|c| c >= ZIP_NON64_MAX_FILES);

    state.lifecycle.tracker().spawn(async move {
        // Own permit and transfer guard in the producer task so stall timeout releases both
        // immediately even if Hyper is blocked on a full channel with a zero-window peer.
        let _permit = permit;
        let _transfer_guard = transfer_guard;
        let result = write_directory_zip(
            writer,
            &canonical_root,
            &lifecycle,
            stall_timeout,
            use_zip64,
        )
        .await;
        if let Err(err) = result {
            let code = match err.kind() {
                io::ErrorKind::TimedOut => ZIP_ABORT_TIMEOUT,
                io::ErrorKind::InvalidData => {
                    if !use_zip64 {
                        force_zip64.store(true, Ordering::Release);
                    }
                    ZIP_ABORT_LIMIT
                }
                _ => ZIP_ABORT_IO,
            };
            // BrokenPipe is expected when the peer aborts the download early.
            tracing::debug!(error = %err, "streaming ZIP producer terminated");
            producer_aborted.store(code, Ordering::Release);
            let _ = tx.try_send(Err(err));
        }
    });

    let stream = GuardedZipStream {
        rx,
        aborted,
        lifecycle: state.lifecycle.clone(),
        trigger_once_on_eof: state.config.once,
        completed: false,
        failed: false,
    };
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    resp.headers_mut()
        .insert(header::CONTENT_DISPOSITION, disposition);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

pub(crate) fn is_safe_zip_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.eq_ignore_ascii_case(STAGING_DIR_NAME)
}

fn metadata_to_zip_datetime(meta: &std::fs::Metadata) -> Option<ZipDateTime> {
    let sys_time = meta.modified().ok()?;
    let dt = OffsetDateTime::from(sys_time);
    let year = dt.year().clamp(1980, 2107);
    Some(
        ZipDateTimeBuilder::new()
            .year(year)
            .month(u32::from(u8::from(dt.month())))
            .day(u32::from(dt.day()))
            .hour(u32::from(dt.hour()))
            .minute(u32::from(dt.minute()))
            .second(u32::from(dt.second()))
            .build(),
    )
}

fn metadata_unix_mode(meta: &std::fs::Metadata, is_dir: bool) -> u16 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Strip setuid/setgid/sticky bits so untrusted receivers never inherit special mode flags.
        let mode = meta.permissions().mode() & 0o0777;
        let file_type = if is_dir { 0o040000 } else { 0o100000 };
        u16::try_from(file_type | mode).unwrap_or(if is_dir { 0o040755 } else { 0o100644 })
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        if is_dir { 0o040755 } else { 0o100644 }
    }
}

async fn write_directory_zip<W>(
    writer: W,
    canonical_root: &Path,
    lifecycle: &LifecycleCoordinator,
    stall_timeout: Duration,
    use_zip64: bool,
) -> io::Result<()>
where
    W: AsyncWrite + Unpin + Send,
{
    let mut zip = if use_zip64 {
        ZipFileWriter::with_tokio(writer)
    } else {
        ZipFileWriter::with_tokio(writer).force_no_zip64()
    };
    let mut stack: Vec<(PathBuf, String, usize)> =
        vec![(canonical_root.to_path_buf(), String::new(), 0)];
    let mut copy_buf = vec![0u8; STREAM_CHUNK_SIZE];
    let mut entries_written: u64 = 0;
    let mut bytes_written: u64 = 0;

    while let Some((dir_path, rel_prefix, depth)) = stack.pop() {
        let mut read_dir = match tokio::fs::read_dir(&dir_path).await {
            Ok(rd) => rd,
            Err(err) => {
                tracing::warn!(path = %dir_path.display(), error = %err, "skipping unreadable directory");
                continue;
            }
        };

        let mut children: Vec<(String, PathBuf)> = Vec::new();
        loop {
            match read_dir.next_entry().await {
                Ok(Some(entry)) => {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !is_safe_zip_segment(&name) {
                        tracing::warn!(entry = %name, "skipping unsafe filename in ZIP stream");
                        continue;
                    }
                    children.push((name, entry.path()));
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(path = %dir_path.display(), error = %err, "error reading directory entry for ZIP");
                    break;
                }
            }
        }

        // Preserve empty subdirectories as zero-byte stored directory entries.
        if children.is_empty() && !rel_prefix.is_empty() {
            let dir_entry_name = format!("{rel_prefix}/");
            entries_written = entries_written.saturating_add(1);
            // Include local header (30) + data descriptor (16) + central directory (46) + extra fields + 2x name len.
            let dir_overhead =
                128u64.saturating_add((dir_entry_name.len() as u64).saturating_mul(2));
            bytes_written = bytes_written.saturating_add(dir_overhead);
            if !use_zip64
                && (entries_written > ZIP32_MAX_ENTRIES || bytes_written > ZIP32_MAX_BYTES)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "shared directory grew past ZIP32 limit; retry download",
                ));
            }
            let mut dir_builder =
                ZipEntryBuilder::new(ZipString::from(dir_entry_name), Compression::Stored)
                    .attribute_compatibility(AttributeCompatibility::Unix);
            if let Ok(meta) = tokio::fs::metadata(&dir_path).await {
                dir_builder = dir_builder.unix_permissions(metadata_unix_mode(&meta, true));
                if let Some(dt) = metadata_to_zip_datetime(&meta) {
                    dir_builder = dir_builder.last_modification_date(dt);
                }
            } else {
                dir_builder = dir_builder.unix_permissions(0o040755);
            }
            tokio::time::timeout(stall_timeout, zip.write_entry_whole(dir_builder, &[]))
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "ZIP download client stalled")
                })?
                .map_err(|e| io::Error::other(format!("zip directory entry failed: {e}")))?;
            continue;
        }

        // Sort descending before pushing onto LIFO stack so entries stream in ascending order.
        children.sort_by(|a, b| b.0.cmp(&a.0));

        for (name, path) in children {
            let Ok(sym_meta) = tokio::fs::symlink_metadata(&path).await else {
                continue;
            };
            let ft = sym_meta.file_type();
            let entry_rel = if rel_prefix.is_empty() {
                name
            } else {
                format!("{rel_prefix}/{name}")
            };

            let target_entry = if is_symlink_or_junction(&sym_meta) {
                // SEC-3 step 7: never follow directory symlinks or junctions; skip any file symlink
                // escaping root or resolving into `.lanpipe-staging`.
                let Ok(target) = tokio::fs::canonicalize(&path).await else {
                    continue;
                };
                if !target.starts_with(canonical_root)
                    || target_enters_staging_dir(canonical_root, &target)
                {
                    tracing::warn!(
                        entry = %entry_rel,
                        "skipping symlink escaping shared directory root or targeting staging"
                    );
                    continue;
                }
                let Ok(target_meta) = tokio::fs::metadata(&target).await else {
                    continue;
                };
                if !target_meta.is_file() {
                    continue;
                }
                Some((target, entry_rel))
            } else if ft.is_dir() {
                if depth < MAX_DIR_WALK_DEPTH {
                    stack.push((path, entry_rel, depth + 1));
                } else {
                    tracing::warn!(
                        entry = %entry_rel,
                        depth = MAX_DIR_WALK_DEPTH,
                        "skipping directory exceeding max ZIP walk depth"
                    );
                }
                None
            } else if ft.is_file() {
                Some((path, entry_rel))
            } else {
                None
            };

            if let Some((target_file, entry_rel)) = target_entry {
                entries_written = entries_written.saturating_add(1);
                // Include local header (30) + data descriptor (16) + central directory (46) + extra fields + 2x name len.
                let header_overhead =
                    128u64.saturating_add((entry_rel.len() as u64).saturating_mul(2));
                let remaining_zip32 = if use_zip64 {
                    None
                } else {
                    if entries_written > ZIP32_MAX_ENTRIES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "shared directory grew past ZIP32 entry limit; retry download",
                        ));
                    }
                    bytes_written = bytes_written.saturating_add(header_overhead);
                    if bytes_written > ZIP32_MAX_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "shared directory grew past ZIP32 size limit; retry download",
                        ));
                    }
                    Some(ZIP32_MAX_BYTES.saturating_sub(bytes_written))
                };
                let added = stream_file_into_zip(
                    &mut zip,
                    &target_file,
                    &entry_rel,
                    &mut copy_buf,
                    lifecycle,
                    stall_timeout,
                    remaining_zip32,
                )
                .await?;
                bytes_written = bytes_written.saturating_add(added);
            }
        }
    }

    let mut inner = tokio::time::timeout(stall_timeout, zip.close())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ZIP download client stalled"))?
        .map_err(|e| io::Error::other(format!("zip finalize failed: {e}")))?
        .into_inner();
    tokio::time::timeout(stall_timeout, inner.shutdown())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ZIP download client stalled"))??;
    Ok(())
}

async fn stream_file_into_zip<W>(
    zip: &mut ZipFileWriter<W>,
    file_path: &Path,
    entry_rel: &str,
    copy_buf: &mut [u8],
    lifecycle: &LifecycleCoordinator,
    stall_timeout: Duration,
    max_bytes_remaining: Option<u64>,
) -> io::Result<u64>
where
    W: AsyncWrite + Unpin + Send,
{
    let mut file = match File::open(file_path).await {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(
                entry = %entry_rel,
                error = %err,
                "skipping unreadable file in ZIP stream"
            );
            return Ok(0);
        }
    };
    let meta = match file.metadata().await {
        Ok(meta) => meta,
        Err(err) => {
            tracing::warn!(
                entry = %entry_rel,
                error = %err,
                "skipping file with unreadable metadata in ZIP stream"
            );
            return Ok(0);
        }
    };
    // Guard against TOCTOU where a regular file is replaced with a directory/FIFO before open
    // (on Unix `File::open` succeeds on directories and would fail later with EISDIR mid-stream).
    if !meta.is_file() {
        tracing::warn!(
            entry = %entry_rel,
            "skipping non-regular entry in ZIP stream"
        );
        return Ok(0);
    }
    let mut builder =
        ZipEntryBuilder::new(ZipString::from(entry_rel.to_owned()), Compression::Stored)
            .attribute_compatibility(AttributeCompatibility::Unix)
            .unix_permissions(metadata_unix_mode(&meta, false));
    if let Some(dt) = metadata_to_zip_datetime(&meta) {
        builder = builder.last_modification_date(dt);
    }

    let mut entry_writer = tokio::time::timeout(stall_timeout, zip.write_entry_stream(builder))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ZIP download client stalled"))?
        .map_err(|e| io::Error::other(format!("zip entry start failed: {e}")))?;

    let mut written: u64 = 0;
    loop {
        let n = file.read(copy_buf).await?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if max_bytes_remaining.is_some_and(|limit| written > limit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "shared directory grew past ZIP32 size limit; retry download",
            ));
        }
        tokio::time::timeout(
            stall_timeout,
            futures_util::AsyncWriteExt::write_all(&mut entry_writer, &copy_buf[..n]),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ZIP download client stalled"))?
        .map_err(|e| io::Error::new(e.kind(), format!("zip stream write failed: {e}")))?;
        lifecycle.touch_activity();
    }

    tokio::time::timeout(stall_timeout, entry_writer.close())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "ZIP download client stalled"))?
        .map_err(|e| io::Error::other(format!("zip entry close failed: {e}")))?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use tokio::sync::broadcast;

    use super::*;

    const ZIP_DUPLEX_CAPACITY: usize = 256 * 1024;

    #[tokio::test]
    async fn skipping_missing_file_before_entry_start_preserves_valid_zip() {
        let dir = tempfile::tempdir().unwrap();
        let ok_file = dir.path().join("ok.txt");
        std::fs::write(&ok_file, b"still readable").unwrap();
        let vanished = dir.path().join("vanished.txt");

        let (events_tx, _) = broadcast::channel(8);
        let lifecycle = LifecycleCoordinator::new(events_tx);
        let (writer, mut reader) = tokio::io::duplex(ZIP_DUPLEX_CAPACITY);

        let producer = tokio::spawn(async move {
            let mut zip = ZipFileWriter::with_tokio(writer).force_no_zip64();
            let mut buf = vec![0u8; 4096];
            stream_file_into_zip(
                &mut zip,
                &vanished,
                "vanished.txt",
                &mut buf,
                &lifecycle,
                Duration::from_secs(5),
                None,
            )
            .await
            .unwrap();
            stream_file_into_zip(
                &mut zip,
                &ok_file,
                "ok.txt",
                &mut buf,
                &lifecycle,
                Duration::from_secs(5),
                None,
            )
            .await
            .unwrap();
            let mut inner = zip.close().await.unwrap().into_inner();
            inner.shutdown().await.unwrap();
        });

        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        producer.await.unwrap();

        let mut archive = async_zip_test::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert_eq!(archive.len(), 1);
        let mut content = String::new();
        archive
            .by_name("ok.txt")
            .unwrap()
            .read_to_string(&mut content)
            .unwrap();
        assert_eq!(content, "still readable");
    }

    #[tokio::test]
    async fn zip_stream_excludes_staging_preserves_empty_dirs_and_writes_compliant_data_descriptor()
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shared");
        let staging = root.join(STAGING_DIR_NAME);
        let empty = root.join("empty_sub");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::write(root.join("visible.txt"), b"hello").unwrap();
        std::fs::write(staging.join("in_flight.part"), b"secret").unwrap();
        let canonical_root = std::fs::canonicalize(&root).unwrap();

        let (events_tx, _) = broadcast::channel(8);
        let lifecycle = LifecycleCoordinator::new(events_tx);
        let (writer, mut reader) = tokio::io::duplex(ZIP_DUPLEX_CAPACITY);

        let producer = tokio::spawn(async move {
            write_directory_zip(
                writer,
                &canonical_root,
                &lifecycle,
                Duration::from_secs(5),
                false,
            )
            .await
            .unwrap();
        });

        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        producer.await.unwrap();

        // Verify Data Descriptor for "visible.txt" carries exact 5-byte sizes, NOT 0xFFFFFFFF.
        let dd_sig = [0x50u8, 0x4b, 0x07, 0x08];
        let dd_pos = bytes
            .windows(4)
            .position(|w| w == dd_sig)
            .expect("data descriptor present");
        let comp_size = u32::from_le_bytes(bytes[dd_pos + 8..dd_pos + 12].try_into().unwrap());
        let uncomp_size = u32::from_le_bytes(bytes[dd_pos + 12..dd_pos + 16].try_into().unwrap());
        assert_eq!(comp_size, 5);
        assert_eq!(uncomp_size, 5);

        let mut archive = async_zip_test::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert_eq!(archive.len(), 2);
        assert!(archive.by_name("visible.txt").is_ok());
        assert!(archive.by_name("empty_sub/").is_ok());
        assert!(archive.by_name(".lanpipe-staging/in_flight.part").is_err());
    }

    #[tokio::test]
    async fn zip_stream_times_out_when_reader_stalls() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shared");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("big.bin"), vec![0xABu8; 768 * 1024]).unwrap();
        let canonical_root = std::fs::canonicalize(&root).unwrap();

        let (events_tx, _) = broadcast::channel(8);
        let lifecycle = LifecycleCoordinator::new(events_tx);
        let (writer, _reader) = tokio::io::duplex(ZIP_DUPLEX_CAPACITY);

        let err = write_directory_zip(
            writer,
            &canonical_root,
            &lifecycle,
            Duration::from_millis(200),
            false,
        )
        .await
        .expect_err("stalled reader must trigger timeout");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
