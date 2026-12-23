use std::io::SeekFrom;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::Stream;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;

use crate::error::AppError;
use crate::lifecycle::{LifecycleCoordinator, ShutdownReason};
use crate::state::AppState;
use crate::transfer::registry::ResourceEntry;

pub const STREAM_CHUNK_SIZE: usize = 64 * 1024;
const DOWNLOAD_CHANNEL_CAPACITY: usize = 4;

/// RFC 5987 `attr-char` encoding set (encodes everything outside RFC 5987 safe token chars).
const RFC5987_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'%')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'{')
    .add(b'}');

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeOutcome {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

/// Parses an RFC 9110 single byte-range header (`bytes=START-END`, `bytes=START-`, `bytes=-SUFFIX`).
/// Multi-range requests fall back to `Full` (`200 OK`) per RFC 9110 §14.1.2.
#[must_use]
pub fn parse_single_byte_range(raw: &str, total_len: u64) -> RangeOutcome {
    let trimmed = raw.trim();
    let Some((unit, spec)) = trimmed.split_once('=') else {
        return RangeOutcome::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return RangeOutcome::Full;
    }

    if spec.contains(',') {
        return RangeOutcome::Full;
    }

    if total_len == 0 {
        return RangeOutcome::Unsatisfiable;
    }

    let Some((start_str, end_str)) = spec.trim().split_once('-') else {
        return RangeOutcome::Unsatisfiable;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        // Suffix range: bytes=-SUFFIX
        let Ok(suffix) = end_str.parse::<u64>() else {
            return RangeOutcome::Unsatisfiable;
        };
        if suffix == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return RangeOutcome::Partial {
            start,
            end: total_len - 1,
        };
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return RangeOutcome::Unsatisfiable;
    };
    if start >= total_len {
        return RangeOutcome::Unsatisfiable;
    }

    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        let Ok(parsed_end) = end_str.parse::<u64>() else {
            return RangeOutcome::Unsatisfiable;
        };
        if parsed_end < start {
            return RangeOutcome::Unsatisfiable;
        }
        parsed_end.min(total_len - 1)
    };

    RangeOutcome::Partial { start, end }
}

/// Builds a safe RFC 5987 `Content-Disposition: attachment` header value.
#[must_use]
pub fn content_disposition_attachment(filename: &str) -> HeaderValue {
    let ascii_fallback: String = filename
        .chars()
        .map(|ch| {
            if ch.is_ascii_graphic() && ch != '"' && ch != '\\' && ch != ';' {
                ch
            } else if ch == ' ' {
                ' '
            } else {
                '_'
            }
        })
        .collect();
    let safe_ascii = if ascii_fallback.trim().is_empty() {
        "download".to_owned()
    } else {
        ascii_fallback
    };
    let encoded = utf8_percent_encode(filename, RFC5987_ENCODE_SET);
    let value = format!("attachment; filename=\"{safe_ascii}\"; filename*=UTF-8''{encoded}");
    HeaderValue::from_str(&value)
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"download\""))
}

/// Serves a single shared file with RFC 9110 `Range` support and constant O(1) memory streaming.
pub async fn serve_file(
    state: &Arc<AppState>,
    entry: &ResourceEntry,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let metadata = tokio::fs::metadata(&entry.canonical_path)
        .await
        .map_err(|_| AppError::NotFound("Shared file is no longer accessible.".to_owned()))?;
    if !metadata.is_file() {
        return Err(AppError::NotFound(
            "Shared file is no longer accessible.".to_owned(),
        ));
    }
    let total_len = metadata.len();

    let range_outcome = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        Some(raw) => parse_single_byte_range(raw, total_len),
        None => RangeOutcome::Full,
    };

    let (status, start, slice_len, content_range) = match range_outcome {
        RangeOutcome::Unsatisfiable => {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            resp.headers_mut()
                .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                resp.headers_mut().insert(header::CONTENT_RANGE, val);
            }
            return Ok(resp);
        }
        RangeOutcome::Full => (StatusCode::OK, 0, total_len, None),
        RangeOutcome::Partial { start, end } => {
            let len = end - start + 1;
            (
                StatusCode::PARTIAL_CONTENT,
                start,
                len,
                Some(format!("bytes {start}-{end}/{total_len}")),
            )
        }
    };

    let content_type = HeaderValue::from_str(&entry.mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let disposition = content_disposition_attachment(&entry.name);

    if *method == Method::HEAD {
        let mut resp = status.into_response();
        let hdrs = resp.headers_mut();
        hdrs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        hdrs.insert(header::CONTENT_TYPE, content_type);
        hdrs.insert(header::CONTENT_DISPOSITION, disposition);
        if let Ok(len_val) = HeaderValue::from_str(&slice_len.to_string()) {
            hdrs.insert(header::CONTENT_LENGTH, len_val);
        }
        if let Some(ref cr) = content_range
            && let Ok(cr_val) = HeaderValue::from_str(cr)
        {
            hdrs.insert(header::CONTENT_RANGE, cr_val);
        }
        return Ok(resp);
    }

    let permit = Arc::clone(&state.download_permits)
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("download semaphore closed".to_owned()))?;
    let transfer_guard = state.lifecycle.begin_transfer();

    let mut file = File::open(&entry.canonical_path)
        .await
        .map_err(|_| AppError::NotFound("Shared file could not be opened.".to_owned()))?;
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(|e| AppError::Internal(format!("file seek failed: {e}")))?;
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(DOWNLOAD_CHANNEL_CAPACITY);
    let stall_timeout = state.config.body_read_timeout;
    let producer_lifecycle = state.lifecycle.clone();
    state.lifecycle.tracker().spawn(async move {
        let _permit = permit;
        let _transfer_guard = transfer_guard;

        let mut remaining = slice_len;
        let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
        while remaining > 0 {
            let want = usize::try_from(remaining.min(STREAM_CHUNK_SIZE as u64))
                .unwrap_or(STREAM_CHUNK_SIZE);
            match file.read(&mut buf[..want]).await {
                Ok(0) => break,
                Ok(n) => {
                    remaining = remaining.saturating_sub(n as u64);
                    let chunk = Bytes::copy_from_slice(&buf[..n]);
                    match tokio::time::timeout(stall_timeout, tx.send(Ok(chunk))).await {
                        Ok(Ok(())) => {
                            producer_lifecycle.touch_activity();
                        }
                        Ok(Err(_)) | Err(_) => break,
                    }
                }
                Err(err) => {
                    let _ = tx.try_send(Err(err));
                    break;
                }
            }
        }
    });

    let stream = GuardedDownloadStream {
        rx,
        lifecycle: state.lifecycle.clone(),
        expected_len: slice_len,
        bytes_sent: 0,
        trigger_once_on_eof: state.config.once && start == 0 && slice_len == total_len,
        completed: false,
    };

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    let hdrs = resp.headers_mut();
    hdrs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    hdrs.insert(header::CONTENT_TYPE, content_type);
    hdrs.insert(header::CONTENT_DISPOSITION, disposition);
    if let Ok(len_val) = HeaderValue::from_str(&slice_len.to_string()) {
        hdrs.insert(header::CONTENT_LENGTH, len_val);
    }
    if let Some(ref cr) = content_range
        && let Ok(cr_val) = HeaderValue::from_str(cr)
    {
        hdrs.insert(header::CONTENT_RANGE, cr_val);
    }

    Ok(resp)
}

struct GuardedDownloadStream {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
    lifecycle: LifecycleCoordinator,
    expected_len: u64,
    bytes_sent: u64,
    trigger_once_on_eof: bool,
    completed: bool,
}

impl GuardedDownloadStream {
    fn mark_completed(&mut self) {
        if !self.completed {
            self.completed = true;
            if self.trigger_once_on_eof {
                self.lifecycle
                    .initiate_shutdown(ShutdownReason::OnceComplete);
            }
        }
    }
}

impl Drop for GuardedDownloadStream {
    fn drop(&mut self) {
        if self.expected_len == 0 {
            self.mark_completed();
        }
    }
}

impl Stream for GuardedDownloadStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                this.lifecycle.touch_activity();
                this.bytes_sent = this.bytes_sent.saturating_add(chunk.len() as u64);
                if this.bytes_sent >= this.expected_len {
                    this.mark_completed();
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(None) => {
                if this.bytes_sent >= this.expected_len {
                    this.mark_completed();
                }
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_byte_ranges_and_rejects_invalid_ones() {
        assert_eq!(
            parse_single_byte_range("bytes=0-1023", 4096),
            RangeOutcome::Partial {
                start: 0,
                end: 1023
            }
        );
        assert_eq!(
            parse_single_byte_range("bytes=100-", 200),
            RangeOutcome::Partial {
                start: 100,
                end: 199
            }
        );
        assert_eq!(
            parse_single_byte_range("bytes=-50", 200),
            RangeOutcome::Partial {
                start: 150,
                end: 199
            }
        );
        // Suffix larger than file clamps to whole file
        assert_eq!(
            parse_single_byte_range("bytes=-500", 200),
            RangeOutcome::Partial { start: 0, end: 199 }
        );
        // End beyond EOF clamps to total - 1
        assert_eq!(
            parse_single_byte_range("bytes=10-9999", 200),
            RangeOutcome::Partial {
                start: 10,
                end: 199
            }
        );
        // Out of bounds / inverted / zero suffix / empty file -> 416
        assert_eq!(
            parse_single_byte_range("bytes=200-250", 200),
            RangeOutcome::Unsatisfiable
        );
        assert_eq!(
            parse_single_byte_range("bytes=50-10", 200),
            RangeOutcome::Unsatisfiable
        );
        assert_eq!(
            parse_single_byte_range("bytes=-0", 200),
            RangeOutcome::Unsatisfiable
        );
        assert_eq!(
            parse_single_byte_range("bytes=0-0", 0),
            RangeOutcome::Unsatisfiable
        );
        // Mixed-case unit prefix per RFC 9110 §14.1
        assert_eq!(
            parse_single_byte_range("Bytes=0-10", 200),
            RangeOutcome::Partial { start: 0, end: 10 }
        );
        // Multi-range falls back to full 200 representation
        assert_eq!(
            parse_single_byte_range("bytes=0-10, 20-30", 200),
            RangeOutcome::Full
        );
    }

    #[test]
    fn content_disposition_escapes_quotes_and_encodes_utf8() {
        let hdr = content_disposition_attachment("café \"draft\".pdf");
        let val = hdr.to_str().unwrap();
        assert!(val.starts_with("attachment; filename=\""));
        assert!(!val.contains("\"\""));
        assert!(val.contains("filename*=UTF-8''caf%C3%A9%20%22draft%22.pdf"));
    }
}
