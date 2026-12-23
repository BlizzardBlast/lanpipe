use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_zip::tokio::write::ZipFileWriter;
use async_zip::{Compression, ZipEntryBuilder, ZipString};
use axum::body::Body;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::error::AppError;
use crate::lifecycle::ShutdownReason;
use crate::state::AppState;
use crate::transfer::download::{STREAM_CHUNK_SIZE, content_disposition_attachment};
use crate::transfer::path_guard::STAGING_DIR_NAME;
use crate::transfer::registry::{MAX_DIR_WALK_DEPTH, ResourceEntry};

const ZIP_DUPLEX_CAPACITY: usize = 256 * 1024;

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
        return Ok(resp);
    }

    let permit = Arc::clone(&state.download_permits)
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("download semaphore closed".to_owned()))?;
    let transfer_guard = state.lifecycle.begin_transfer();

    let (writer, reader) = tokio::io::duplex(ZIP_DUPLEX_CAPACITY);
    let canonical_root = entry.canonical_path.clone();
    let lifecycle = state.lifecycle.clone();
    let trigger_once = state.config.once;
    let stall_timeout = state.config.body_read_timeout;

    state.lifecycle.tracker().spawn(async move {
        let _permit = permit;
        let _guard = transfer_guard;

        let result = write_directory_zip(writer, &canonical_root, &lifecycle, stall_timeout).await;
        match result {
            Ok(()) => {
                if trigger_once {
                    lifecycle.initiate_shutdown(ShutdownReason::OnceComplete);
                }
            }
            Err(err) => {
                // BrokenPipe is expected when the peer aborts the download early.
                tracing::debug!(error = %err, "streaming ZIP producer terminated");
            }
        }
    });

    let stream = ReaderStream::with_capacity(reader, STREAM_CHUNK_SIZE);
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    resp.headers_mut()
        .insert(header::CONTENT_DISPOSITION, disposition);
    Ok(resp)
}

async fn write_directory_zip(
    writer: tokio::io::DuplexStream,
    canonical_root: &Path,
    lifecycle: &crate::lifecycle::LifecycleCoordinator,
    stall_timeout: Duration,
) -> std::io::Result<()> {
    let mut zip = ZipFileWriter::with_tokio(writer);
    let mut stack: Vec<(PathBuf, String, usize)> =
        vec![(canonical_root.to_path_buf(), String::new(), 0)];
    let mut copy_buf = vec![0u8; STREAM_CHUNK_SIZE];

    while let Some((dir_path, rel_prefix, depth)) = stack.pop() {
        let mut read_dir = match tokio::fs::read_dir(&dir_path).await {
            Ok(rd) => rd,
            Err(err) => {
                tracing::warn!(path = %dir_path.display(), error = %err, "skipping unreadable directory");
                continue;
            }
        };

        let mut children: Vec<(String, PathBuf)> = Vec::new();
        while let Ok(Some(entry)) = read_dir.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case(STAGING_DIR_NAME) {
                continue;
            }
            children.push((name, entry.path()));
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

            if ft.is_symlink() {
                // SEC-3 step 7: never follow directory symlinks; skip any file symlink escaping root.
                let Ok(target) = tokio::fs::canonicalize(&path).await else {
                    continue;
                };
                if !target.starts_with(canonical_root) {
                    tracing::warn!(
                        entry = %entry_rel,
                        "skipping symlink escaping shared directory root"
                    );
                    continue;
                }
                let Ok(target_meta) = tokio::fs::metadata(&target).await else {
                    continue;
                };
                if !target_meta.is_file() {
                    continue;
                }
                stream_file_into_zip(
                    &mut zip,
                    &target,
                    &entry_rel,
                    &mut copy_buf,
                    lifecycle,
                    stall_timeout,
                )
                .await?;
            } else if ft.is_dir() {
                if depth < MAX_DIR_WALK_DEPTH {
                    stack.push((path, entry_rel, depth + 1));
                }
            } else if ft.is_file() {
                stream_file_into_zip(
                    &mut zip,
                    &path,
                    &entry_rel,
                    &mut copy_buf,
                    lifecycle,
                    stall_timeout,
                )
                .await?;
            }
        }
    }

    let mut inner = tokio::time::timeout(stall_timeout, zip.close())
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "ZIP download client stalled")
        })?
        .map_err(|e| std::io::Error::other(format!("zip finalize failed: {e}")))?
        .into_inner();
    tokio::time::timeout(stall_timeout, inner.shutdown())
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "ZIP download client stalled")
        })??;
    Ok(())
}

async fn stream_file_into_zip(
    zip: &mut ZipFileWriter<tokio::io::DuplexStream>,
    file_path: &Path,
    entry_rel: &str,
    copy_buf: &mut [u8],
    lifecycle: &crate::lifecycle::LifecycleCoordinator,
    stall_timeout: Duration,
) -> std::io::Result<()> {
    let mut file = match File::open(file_path).await {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(
                entry = %entry_rel,
                error = %err,
                "skipping unreadable file in ZIP stream"
            );
            return Ok(());
        }
    };
    let builder = ZipEntryBuilder::new(ZipString::from(entry_rel.to_owned()), Compression::Stored);
    let mut entry_writer = tokio::time::timeout(stall_timeout, zip.write_entry_stream(builder))
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "ZIP download client stalled")
        })?
        .map_err(|e| std::io::Error::other(format!("zip entry start failed: {e}")))?;

    loop {
        let n = file.read(copy_buf).await?;
        if n == 0 {
            break;
        }
        tokio::time::timeout(
            stall_timeout,
            futures_util::AsyncWriteExt::write_all(&mut entry_writer, &copy_buf[..n]),
        )
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "ZIP download client stalled")
        })?
        .map_err(|e| std::io::Error::new(e.kind(), format!("zip stream write failed: {e}")))?;
        lifecycle.touch_activity();
    }

    tokio::time::timeout(stall_timeout, entry_writer.close())
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "ZIP download client stalled")
        })?
        .map_err(|e| std::io::Error::other(format!("zip entry close failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use tokio::sync::broadcast;

    use super::*;
    use crate::lifecycle::LifecycleCoordinator;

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
            let mut zip = ZipFileWriter::with_tokio(writer);
            let mut buf = vec![0u8; 4096];
            // Missing file must be skipped cleanly instead of aborting the ZIP stream
            stream_file_into_zip(
                &mut zip,
                &vanished,
                "vanished.txt",
                &mut buf,
                &lifecycle,
                Duration::from_secs(5),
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
    async fn zip_stream_excludes_lanpipe_staging_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shared");
        let staging = root.join(STAGING_DIR_NAME);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(root.join("visible.txt"), b"hello").unwrap();
        std::fs::write(staging.join("in_flight.part"), b"secret").unwrap();
        let canonical_root = std::fs::canonicalize(&root).unwrap();

        let (events_tx, _) = broadcast::channel(8);
        let lifecycle = LifecycleCoordinator::new(events_tx);
        let (writer, mut reader) = tokio::io::duplex(ZIP_DUPLEX_CAPACITY);

        let producer = tokio::spawn(async move {
            write_directory_zip(writer, &canonical_root, &lifecycle, Duration::from_secs(5))
                .await
                .unwrap();
        });

        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        producer.await.unwrap();

        let mut archive = async_zip_test::ZipArchive::new(Cursor::new(bytes)).unwrap();
        assert_eq!(archive.len(), 1);
        assert!(archive.by_name("visible.txt").is_ok());
        assert!(archive.by_name(".lanpipe-staging/in_flight.part").is_err());
    }

    #[tokio::test]
    async fn zip_stream_times_out_when_reader_stalls() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shared");
        std::fs::create_dir_all(&root).unwrap();
        // Exceed duplex buffer so writes block until stall timeout fires.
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
        )
        .await
        .expect_err("stalled reader must trigger timeout");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    }
}
