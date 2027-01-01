use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::Stream;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use time::OffsetDateTime;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;

use crate::error::AppError;
use crate::lifecycle::{LifecycleCoordinator, ShutdownReason};
use crate::state::AppState;
use crate::transfer::registry::ResourceEntry;

pub const STREAM_CHUNK_SIZE: usize = 64 * 1024;
const DOWNLOAD_CHANNEL_CAPACITY: usize = 4;

const ABORT_NONE: u8 = 0;
const ABORT_TIMEOUT: u8 = 1;
const ABORT_UNEXPECTED_EOF: u8 = 2;
const ABORT_IO: u8 = 3;

const HTTP_DATE_FORMAT_STR: &str =
    "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT";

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

fn parse_ascii_digits_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok()
}

/// Parses an RFC 9110 single byte-range header (`bytes=START-END`, `bytes=START-`, `bytes=-SUFFIX`).
/// Multi-range and syntactically invalid headers fall back to `Full` (`200 OK`) per RFC 9110 §14.2.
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

    let Some((start_str, end_str)) = spec.trim().split_once('-') else {
        return RangeOutcome::Full;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        // Suffix range: bytes=-SUFFIX
        let Some(suffix) = parse_ascii_digits_u64(end_str) else {
            return RangeOutcome::Full;
        };
        if total_len == 0 || suffix == 0 {
            return RangeOutcome::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return RangeOutcome::Partial {
            start,
            end: total_len - 1,
        };
    }

    let Some(start) = parse_ascii_digits_u64(start_str) else {
        return RangeOutcome::Full;
    };
    let parsed_end = if end_str.is_empty() {
        None
    } else {
        let Some(val) = parse_ascii_digits_u64(end_str) else {
            return RangeOutcome::Full;
        };
        Some(val)
    };

    if let Some(e) = parsed_end
        && e < start
    {
        return RangeOutcome::Full;
    }

    if total_len == 0 || start >= total_len {
        return RangeOutcome::Unsatisfiable;
    }

    let end = match parsed_end {
        None => total_len - 1,
        Some(e) => e.min(total_len - 1),
    };

    RangeOutcome::Partial { start, end }
}

fn format_file_etag(len: u64, modified: Option<SystemTime>) -> String {
    let (secs, nanos) = modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
    format!("\"{len:x}-{secs:x}-{nanos:x}\"")
}

fn format_http_date(modified: SystemTime) -> Option<String> {
    static HTTP_DATE_DESC: OnceLock<
        Option<Vec<time::format_description::BorrowedFormatItem<'static>>>,
    > = OnceLock::new();
    let desc = HTTP_DATE_DESC
        .get_or_init(|| time::format_description::parse_borrowed::<2>(HTTP_DATE_FORMAT_STR).ok())
        .as_ref()?;
    let dt = OffsetDateTime::from(modified);
    dt.format(desc).ok()
}

fn if_range_allows_partial(headers: &HeaderMap, etag: &str, last_modified: Option<&str>) -> bool {
    let mut iter = headers.get_all(header::IF_RANGE).iter();
    let Some(first) = iter.next() else {
        return true;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let trimmed = raw.trim();
    let is_weak = trimmed
        .get(..2)
        .is_some_and(|p| p.eq_ignore_ascii_case("W/"));
    if trimmed.starts_with('"') || is_weak {
        // RFC 9110 §13.1.5 requires strong comparison for If-Range ETag.
        !is_weak && trimmed == etag
    } else {
        last_modified.is_some_and(|lm| trimmed == lm)
    }
}

/// Builds a safe RFC 5987 `Content-Disposition: attachment` header value.
#[must_use]
pub fn content_disposition_attachment(filename: &str) -> HeaderValue {
    let ascii_fallback: String = filename
        .chars()
        .map(|ch| {
            if ch.is_ascii_graphic() && !matches!(ch, '"' | '\\' | '/' | ';') {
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

fn resolve_range_headers(
    headers: &HeaderMap,
    total_len: u64,
    etag: &str,
    last_modified: Option<&str>,
) -> (StatusCode, u64, u64, Option<String>) {
    let mut range_iter = headers.get_all(header::RANGE).iter();
    let range_outcome = match (range_iter.next(), range_iter.next()) {
        (Some(first), None) if if_range_allows_partial(headers, etag, last_modified) => {
            first.to_str().ok().map_or(RangeOutcome::Full, |raw| {
                parse_single_byte_range(raw, total_len)
            })
        }
        _ => RangeOutcome::Full,
    };

    match range_outcome {
        RangeOutcome::Unsatisfiable => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            0,
            0,
            Some(format!("bytes */{total_len}")),
        ),
        RangeOutcome::Full => (StatusCode::OK, 0, total_len, None),
        RangeOutcome::Partial { start, end } => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{total_len}")),
        ),
    }
}

fn apply_file_headers(
    hdrs: &mut HeaderMap,
    content_type: HeaderValue,
    disposition: HeaderValue,
    slice_len: u64,
    content_range: Option<&str>,
    etag: &str,
    last_modified: Option<&str>,
) {
    hdrs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    hdrs.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    hdrs.insert(header::CONTENT_TYPE, content_type);
    hdrs.insert(header::CONTENT_DISPOSITION, disposition);
    if let Ok(len_val) = HeaderValue::from_str(&slice_len.to_string()) {
        hdrs.insert(header::CONTENT_LENGTH, len_val);
    }
    if let Some(cr) = content_range
        && let Ok(cr_val) = HeaderValue::from_str(cr)
    {
        hdrs.insert(header::CONTENT_RANGE, cr_val);
    }
    if let Ok(etag_val) = HeaderValue::from_str(etag) {
        hdrs.insert(header::ETAG, etag_val);
    }
    if let Some(lm) = last_modified
        && let Ok(lm_val) = HeaderValue::from_str(lm)
    {
        hdrs.insert(header::LAST_MODIFIED, lm_val);
    }
}

/// Serves a single shared file with RFC 9110 `Range` / `If-Range` support and constant O(1) memory streaming.
pub async fn serve_file(
    state: &Arc<AppState>,
    entry: &ResourceEntry,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let content_type = HeaderValue::from_str(&entry.mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let disposition = content_disposition_attachment(&entry.name);

    if *method == Method::HEAD {
        let metadata = tokio::fs::metadata(&entry.canonical_path)
            .await
            .map_err(|_| AppError::NotFound("Shared file is no longer accessible.".to_owned()))?;
        if !metadata.is_file() {
            return Err(AppError::NotFound(
                "Shared file is no longer accessible.".to_owned(),
            ));
        }
        let total_len = metadata.len();
        let modified = metadata.modified().ok();
        let etag = format_file_etag(total_len, modified);
        let last_modified = modified.and_then(format_http_date);

        // RFC 9110 §14.2: Range handling is defined only for GET; HEAD always returns 200 OK.
        let mut resp = StatusCode::OK.into_response();
        apply_file_headers(
            resp.headers_mut(),
            content_type,
            disposition,
            total_len,
            None,
            &etag,
            last_modified.as_deref(),
        );
        return Ok(resp);
    }

    // Acquire permit and open the file BEFORE reading metadata so Content-Length, ETag,
    // and the streamed bytes always come from the exact same open inode (no TOCTOU).
    let permit = Arc::clone(&state.download_permits)
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("download semaphore closed".to_owned()))?;
    let transfer_guard = state.lifecycle.begin_transfer();

    let mut file = File::open(&entry.canonical_path)
        .await
        .map_err(|_| AppError::NotFound("Shared file is no longer accessible.".to_owned()))?;
    let metadata = file
        .metadata()
        .await
        .map_err(|_| AppError::NotFound("Shared file is no longer accessible.".to_owned()))?;
    if !metadata.is_file() {
        return Err(AppError::NotFound(
            "Shared file is no longer accessible.".to_owned(),
        ));
    }

    let total_len = metadata.len();
    let modified = metadata.modified().ok();
    let etag = format_file_etag(total_len, modified);
    let last_modified = modified.and_then(format_http_date);
    let (status, start, slice_len, content_range) =
        resolve_range_headers(headers, total_len, &etag, last_modified.as_deref());

    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        let hdrs = resp.headers_mut();
        hdrs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        hdrs.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
        if let Some(ref cr) = content_range
            && let Ok(val) = HeaderValue::from_str(cr)
        {
            hdrs.insert(header::CONTENT_RANGE, val);
        }
        if let Ok(etag_val) = HeaderValue::from_str(&etag) {
            hdrs.insert(header::ETAG, etag_val);
        }
        if let Some(ref lm) = last_modified
            && let Ok(lm_val) = HeaderValue::from_str(lm)
        {
            hdrs.insert(header::LAST_MODIFIED, lm_val);
        }
        return Ok(resp);
    }

    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(|e| AppError::Internal(format!("file seek failed: {e}")))?;
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(DOWNLOAD_CHANNEL_CAPACITY);
    let aborted = Arc::new(AtomicU8::new(ABORT_NONE));
    let producer_aborted = Arc::clone(&aborted);
    let stall_timeout = state.config.body_read_timeout;
    let producer_lifecycle = state.lifecycle.clone();
    state.lifecycle.tracker().spawn(async move {
        // Own permit and transfer guard in the producer task so stall timeout releases both
        // immediately even if Hyper is blocked on a full channel with a zero-window peer.
        let _permit = permit;
        let _transfer_guard = transfer_guard;
        let mut remaining = slice_len;
        let mut buf = vec![0u8; STREAM_CHUNK_SIZE];
        while remaining > 0 {
            let want = usize::try_from(remaining.min(STREAM_CHUNK_SIZE as u64))
                .unwrap_or(STREAM_CHUNK_SIZE);
            match file.read(&mut buf[..want]).await {
                Ok(0) => {
                    producer_aborted.store(ABORT_UNEXPECTED_EOF, Ordering::Release);
                    let _ = tx.try_send(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "shared file shrunk during download",
                    )));
                    break;
                }
                Ok(n) => {
                    remaining = remaining.saturating_sub(n as u64);
                    let chunk = Bytes::copy_from_slice(&buf[..n]);
                    match tokio::time::timeout(stall_timeout, tx.send(Ok(chunk))).await {
                        Ok(Ok(())) => {
                            producer_lifecycle.touch_activity();
                        }
                        Ok(Err(_)) => break,
                        Err(_) => {
                            producer_aborted.store(ABORT_TIMEOUT, Ordering::Release);
                            let _ = tx.try_send(Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                "download client stalled",
                            )));
                            break;
                        }
                    }
                }
                Err(err) => {
                    producer_aborted.store(ABORT_IO, Ordering::Release);
                    let _ = tx.try_send(Err(err));
                    break;
                }
            }
        }
    });

    let stream = GuardedDownloadStream {
        rx,
        aborted,
        lifecycle: state.lifecycle.clone(),
        expected_len: slice_len,
        bytes_sent: 0,
        trigger_once_on_eof: state.config.once && start == 0 && slice_len == total_len,
        polled: false,
        completed: false,
        failed: false,
    };

    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    apply_file_headers(
        resp.headers_mut(),
        content_type,
        disposition,
        slice_len,
        content_range.as_deref(),
        &etag,
        last_modified.as_deref(),
    );

    Ok(resp)
}

struct GuardedDownloadStream {
    rx: mpsc::Receiver<Result<Bytes, io::Error>>,
    aborted: Arc<AtomicU8>,
    lifecycle: LifecycleCoordinator,
    expected_len: u64,
    bytes_sent: u64,
    trigger_once_on_eof: bool,
    polled: bool,
    completed: bool,
    failed: bool,
}

fn abort_code_to_io_error(code: u8) -> io::Error {
    match code {
        ABORT_TIMEOUT => io::Error::new(io::ErrorKind::TimedOut, "download client stalled"),
        ABORT_UNEXPECTED_EOF => io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "shared file shrunk during download",
        ),
        _ => io::Error::other("download stream aborted"),
    }
}

impl GuardedDownloadStream {
    fn mark_completed(&mut self) {
        if !self.completed && !self.failed {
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
        // Hyper may drop the body stream after receiving the final Content-Length chunk
        // without polling for Poll::Ready(None), so trigger --once completion here too.
        // Require `polled` so an unstarted 0-byte download cancelled pre-send does not trigger --once.
        if self.polled
            && !self.failed
            && self.aborted.load(Ordering::Acquire) == ABORT_NONE
            && self.bytes_sent >= self.expected_len
        {
            self.mark_completed();
        }
    }
}

impl Stream for GuardedDownloadStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        this.polled = true;
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                this.lifecycle.touch_activity();
                this.bytes_sent = this.bytes_sent.saturating_add(chunk.len() as u64);
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(err))) => {
                this.failed = true;
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(None) => {
                let code = this.aborted.load(Ordering::Acquire);
                if code != ABORT_NONE && !this.failed {
                    this.failed = true;
                    return Poll::Ready(Some(Err(abort_code_to_io_error(code))));
                }
                if !this.failed && this.bytes_sent >= this.expected_len {
                    this.mark_completed();
                }
                Poll::Ready(None)
            }
            Poll::Pending => {
                let code = this.aborted.load(Ordering::Acquire);
                if code != ABORT_NONE {
                    this.failed = true;
                    Poll::Ready(Some(Err(abort_code_to_io_error(code))))
                } else {
                    Poll::Pending
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_byte_ranges_and_ignores_invalid_syntax() {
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
        // Inverted int-range (last-pos < first-pos) is syntactically invalid per RFC 9110 §14.1.2 -> 200 Full
        assert_eq!(
            parse_single_byte_range("bytes=50-10", 200),
            RangeOutcome::Full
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
        // Multi-range and invalid syntax (leading '+', non-digits) fall back to 200 Full
        assert_eq!(
            parse_single_byte_range("bytes=0-10, 20-30", 200),
            RangeOutcome::Full
        );
        assert_eq!(
            parse_single_byte_range("bytes=abc", 200),
            RangeOutcome::Full
        );
        assert_eq!(
            parse_single_byte_range("bytes=abc-def", 200),
            RangeOutcome::Full
        );
        assert_eq!(
            parse_single_byte_range("bytes=0-1-2", 200),
            RangeOutcome::Full
        );
        assert_eq!(
            parse_single_byte_range("bytes=+0-+10", 200),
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

    #[test]
    fn if_range_validates_strong_etag_and_http_date() {
        let mut hdrs = HeaderMap::new();
        hdrs.insert(header::IF_RANGE, HeaderValue::from_static("\"abc\""));
        assert!(if_range_allows_partial(&hdrs, "\"abc\"", None));
        assert!(!if_range_allows_partial(&hdrs, "\"def\"", None));

        hdrs.insert(header::IF_RANGE, HeaderValue::from_static("W/\"abc\""));
        assert!(!if_range_allows_partial(&hdrs, "\"abc\"", None));

        let date = "Wed, 23 Dec 2026 12:00:00 GMT";
        hdrs.insert(header::IF_RANGE, HeaderValue::from_static(date));
        assert!(if_range_allows_partial(&hdrs, "\"abc\"", Some(date)));
        assert!(!if_range_allows_partial(
            &hdrs,
            "\"abc\"",
            Some("Thu, 24 Dec 2026 12:00:00 GMT")
        ));
    }
}
