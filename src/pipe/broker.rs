use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::{Buf, Bytes};
use parking_lot::RwLock;
use time::OffsetDateTime;
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;

use crate::lifecycle::LifecycleCoordinator;
use crate::pipe::ring_buffer::{PipeBacklog, PipeRingBuffer, SharedPipeFrame};

pub const PIPE_BROADCAST_CAPACITY: usize = 1024;
pub const STDIN_READ_CHUNK_BYTES: usize = 8 * 1024;
pub const PARTIAL_LINE_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone)]
pub enum PipeEvent {
    Frame(SharedPipeFrame),
    Eof { total_frames: u64 },
}

/// Coordinates the bounded late-joiner ring buffer and non-blocking live broadcast channel.
pub struct PipeHub {
    buffer: RwLock<PipeRingBuffer>,
    tx: broadcast::Sender<PipeEvent>,
}

impl PipeHub {
    #[must_use]
    pub fn new(max_lines: usize, max_bytes: usize) -> Self {
        let (tx, _) = broadcast::channel(PIPE_BROADCAST_CAPACITY);
        Self {
            buffer: RwLock::new(PipeRingBuffer::new(max_lines, max_bytes)),
            tx,
        }
    }

    pub fn push_line(&self, text: String) -> SharedPipeFrame {
        let ts_ms = current_unix_timestamp_ms();
        let mut buf = self.buffer.write();
        let frame = buf.push(text, ts_ms);
        let _ = self.tx.send(PipeEvent::Frame(frame.clone()));
        frame
    }

    pub fn push_truncated_line(&self, text: String) -> SharedPipeFrame {
        let ts_ms = current_unix_timestamp_ms();
        let mut buf = self.buffer.write();
        let frame = buf.push_truncated(text, ts_ms);
        let _ = self.tx.send(PipeEvent::Frame(frame.clone()));
        frame
    }

    pub fn mark_eof(&self) {
        let mut buf = self.buffer.write();
        if let Some(total_frames) = buf.mark_eof() {
            let _ = self.tx.send(PipeEvent::Eof { total_frames });
        }
    }

    /// Atomically subscribes to the broadcast channel and captures the ring buffer snapshot
    /// under the same read lock so subscribers experience zero gaps and zero duplicates.
    #[must_use]
    pub fn subscribe_with_backlog(&self) -> (PipeBacklog, broadcast::Receiver<PipeEvent>) {
        let buf = self.buffer.read();
        let rx = self.tx.subscribe();
        let backlog = buf.snapshot();
        (backlog, rx)
    }

    #[must_use]
    pub fn max_lines(&self) -> usize {
        self.buffer.read().max_lines()
    }

    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.buffer.read().max_bytes()
    }
}

#[must_use]
pub fn current_unix_timestamp_ms() -> i64 {
    let nanos = OffsetDateTime::now_utc().unix_timestamp_nanos();
    i64::try_from(nanos / 1_000_000).unwrap_or(i64::MAX)
}

struct ChannelAsyncRead {
    rx: mpsc::Receiver<io::Result<Bytes>>,
    current: Bytes,
    closed: bool,
}

impl ChannelAsyncRead {
    fn new(rx: mpsc::Receiver<io::Result<Bytes>>) -> Self {
        Self {
            rx,
            current: Bytes::new(),
            closed: false,
        }
    }
}

impl AsyncRead for ChannelAsyncRead {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }

        loop {
            if !self.current.is_empty() {
                let take = buf.remaining().min(self.current.len());
                buf.put_slice(&self.current[..take]);
                self.current.advance(take);
                return Poll::Ready(Ok(()));
            }
            if self.closed {
                return Poll::Ready(Ok(()));
            }
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    if !bytes.is_empty() {
                        self.current = bytes;
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    self.closed = true;
                    return Poll::Ready(Err(err));
                }
                Poll::Ready(None) => {
                    self.closed = true;
                    return Poll::Ready(Ok(()));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Spawns a non-blocking reader task for `std::io::stdin()` (`FR-4.1`, `FR-4.3`).
///
/// Uses a detached OS reader thread instead of `tokio::io::stdin()` so a silent, open
/// upstream pipe never blocks `tokio::runtime::Runtime` teardown on shutdown (`NFR-6`).
pub fn spawn_stdin_reader(
    hub: Arc<PipeHub>,
    lifecycle: LifecycleCoordinator,
) -> tokio::task::JoinHandle<()> {
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(4);
    let hub_for_spawn_err = Arc::clone(&hub);
    if let Err(err) = std::thread::Builder::new()
        .name("lanpipe-stdin".to_owned())
        .spawn(move || {
            let stdin = io::stdin();
            let guard = stdin.lock();
            pump_blocking_reader(guard, &tx);
        })
    {
        tracing::warn!(error = %err, "failed to spawn stdin reader thread");
        hub_for_spawn_err.mark_eof();
    }
    spawn_reader_task(ChannelAsyncRead::new(rx), hub, lifecycle)
}

fn pump_blocking_reader<R: io::Read>(mut reader: R, tx: &mpsc::Sender<io::Result<Bytes>>) {
    let mut buf = [0u8; STDIN_READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx
                    .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
                    .is_err()
                {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                let _ = tx.blocking_send(Err(err));
                break;
            }
        }
    }
}

/// Spawns a generic async byte-stream reader that splits lines on `\n` (stripping `\r`),
/// flushes partial lines on a `50 ms` timer without splitting multi-byte UTF-8 sequences,
/// enforces O(1) memory on newline-free streams, and exits immediately on cancellation.
pub fn spawn_reader_task<R>(
    mut reader: R,
    hub: Arc<PipeHub>,
    lifecycle: LifecycleCoordinator,
) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let cancel = lifecycle.cancel_token();
    let max_line_cap = hub.max_bytes().min(64 * 1024);

    // Intentionally spawned outside `TaskTracker` so a silent/open upstream stdin pipe
    // never blocks graceful shutdown; `cancel_token` exits the select loop immediately.
    tokio::spawn(async move {
        let mut chunk = [0u8; STDIN_READ_CHUNK_BYTES];
        let mut pending: Vec<u8> = Vec::with_capacity(STDIN_READ_CHUNK_BYTES);
        let mut discarding_until_newline = false;
        let mut saw_trailing_cr = false;
        let mut flush_deadline: Option<Instant> = None;

        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    break;
                }
                () = wait_deadline(flush_deadline) => {
                    flush_partial_utf8(&mut pending, &mut saw_trailing_cr, &hub);
                    flush_deadline = if pending.is_empty() {
                        None
                    } else {
                        Some(Instant::now() + PARTIAL_LINE_FLUSH_INTERVAL)
                    };
                }
                read_res = reader.read(&mut chunk) => {
                    match read_res {
                        Ok(0) => {
                            if !pending.is_empty() && !discarding_until_newline && pending != b"\r" {
                                emit_line_bytes(&pending, &hub);
                            }
                            hub.mark_eof();
                            break;
                        }
                        Ok(n) => {
                            lifecycle.touch_activity();
                            process_chunk(
                                &chunk[..n],
                                &mut pending,
                                &mut discarding_until_newline,
                                &mut saw_trailing_cr,
                                max_line_cap,
                                &hub,
                            );
                            if pending.is_empty() {
                                flush_deadline = None;
                            } else if flush_deadline.is_none() {
                                flush_deadline = Some(Instant::now() + PARTIAL_LINE_FLUSH_INTERVAL);
                            }
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "pipe reader I/O error");
                            if !pending.is_empty() && !discarding_until_newline && pending != b"\r" {
                                emit_line_bytes(&pending, &hub);
                            }
                            hub.mark_eof();
                            break;
                        }
                    }
                }
            }
        }
    })
}

async fn wait_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

fn process_chunk(
    bytes: &[u8],
    pending: &mut Vec<u8>,
    discarding_until_newline: &mut bool,
    saw_trailing_cr: &mut bool,
    max_line_cap: usize,
    hub: &PipeHub,
) {
    let mut rest = bytes;
    if *saw_trailing_cr {
        *saw_trailing_cr = false;
        if let Some(after_lf) = rest.strip_prefix(b"\n") {
            rest = after_lf;
            if rest.is_empty() {
                return;
            }
        }
    }
    while !rest.is_empty() {
        if *discarding_until_newline {
            match rest.iter().position(|&b| b == b'\n') {
                Some(nl_idx) => {
                    *discarding_until_newline = false;
                    rest = &rest[nl_idx + 1..];
                    continue;
                }
                None => return,
            }
        }

        if let Some(nl_idx) = rest.iter().position(|&b| b == b'\n') {
            let mut segment = &rest[..nl_idx];
            if let Some(stripped) = segment.strip_suffix(b"\r") {
                segment = stripped;
            } else if segment.is_empty() && pending.last() == Some(&b'\r') {
                pending.pop();
            }

            if pending.is_empty() {
                if segment.len() > max_line_cap {
                    let safe_cut = floor_utf8_prefix(segment, max_line_cap);
                    let oversized = String::from_utf8_lossy(&segment[..safe_cut]).into_owned();
                    hub.push_truncated_line(oversized);
                } else {
                    emit_line_bytes(segment, hub);
                }
            } else {
                let remaining_cap = max_line_cap.saturating_sub(pending.len());
                if segment.len() > remaining_cap {
                    let safe_cut = floor_utf8_prefix(segment, remaining_cap);
                    pending.extend_from_slice(&segment[..safe_cut]);
                    trim_trailing_incomplete_utf8(pending);
                    let oversized = String::from_utf8_lossy(pending).into_owned();
                    hub.push_truncated_line(oversized);
                    clear_pending(pending);
                } else {
                    pending.extend_from_slice(segment);
                    emit_line_bytes(pending, hub);
                    clear_pending(pending);
                }
            }
            rest = &rest[nl_idx + 1..];
        } else {
            let available = max_line_cap.saturating_sub(pending.len());
            if rest.len() > available {
                let safe_cut = floor_utf8_prefix(rest, available);
                pending.extend_from_slice(&rest[..safe_cut]);
                trim_trailing_incomplete_utf8(pending);
                let oversized = String::from_utf8_lossy(pending).into_owned();
                hub.push_truncated_line(oversized);
                clear_pending(pending);
                *discarding_until_newline = true;
            } else {
                pending.extend_from_slice(rest);
            }
            return;
        }
    }
}

fn trim_trailing_incomplete_utf8(pending: &mut Vec<u8>) {
    if let Some(split_at) = trailing_incomplete_utf8_start(pending) {
        pending.truncate(split_at);
    }
}

fn floor_utf8_prefix(bytes: &[u8], max_len: usize) -> usize {
    let mut end = max_len.min(bytes.len());
    // Back off only if `end` splits a multi-byte UTF-8 sequence (at most 3 continuation bytes).
    if end < bytes.len() && (bytes[end] & 0xC0) == 0x80 {
        let mut back = 0usize;
        while end > 0 && back < 3 && (bytes[end - 1] & 0xC0) == 0x80 {
            end -= 1;
            back += 1;
        }
        if end > 0 && (bytes[end - 1] & 0xC0) == 0xC0 {
            end -= 1;
        }
    }
    end
}

fn clear_pending(pending: &mut Vec<u8>) {
    pending.clear();
    if pending.capacity() > STDIN_READ_CHUNK_BYTES * 4 {
        pending.shrink_to(STDIN_READ_CHUNK_BYTES);
    }
}

fn emit_line_bytes(raw: &[u8], hub: &PipeHub) {
    let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
    let text = String::from_utf8_lossy(trimmed).into_owned();
    hub.push_line(text);
}

/// Returns the byte index where a trailing incomplete UTF-8 sequence begins, if any.
fn trailing_incomplete_utf8_start(bytes: &[u8]) -> Option<usize> {
    let len = bytes.len();
    let max_back = len.min(4);
    for back in 1..=max_back {
        let idx = len - back;
        let b = bytes[idx];
        if (b & 0x80) == 0 {
            return None;
        }
        if (b & 0xC0) == 0x80 {
            continue;
        }
        let expected_len = if (b & 0xE0) == 0xC0 {
            2
        } else if (b & 0xF0) == 0xE0 {
            3
        } else if (b & 0xF8) == 0xF0 {
            4
        } else {
            return None;
        };
        return (back < expected_len).then_some(idx);
    }
    None
}

fn flush_partial_utf8(pending: &mut Vec<u8>, saw_trailing_cr: &mut bool, hub: &PipeHub) {
    if pending.is_empty() {
        return;
    }

    if let Some(split_at) = trailing_incomplete_utf8_start(pending) {
        if split_at > 0 {
            let prefix = String::from_utf8_lossy(&pending[..split_at]).into_owned();
            hub.push_line(prefix);
            pending.drain(..split_at);
            return;
        }
        // Only incomplete bytes remained across the full flush interval; emit lossy to avoid stalling.
        let lossy = String::from_utf8_lossy(pending).into_owned();
        hub.push_line(lossy);
        clear_pending(pending);
        return;
    }

    if pending.last() == Some(&b'\r') {
        pending.pop();
        *saw_trailing_cr = true;
        if pending.is_empty() {
            return;
        }
    }

    let text = String::from_utf8_lossy(pending).into_owned();
    hub.push_line(text);
    clear_pending(pending);
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;
    use tokio::sync::broadcast;

    use super::*;

    fn test_lifecycle() -> LifecycleCoordinator {
        let (tx, _) = broadcast::channel(16);
        LifecycleCoordinator::new(tx)
    }

    #[tokio::test]
    async fn splits_lf_and_crlf_and_emits_eof() {
        let hub = Arc::new(PipeHub::new(100, 64 * 1024));
        let lifecycle = test_lifecycle();
        let (mut writer, reader) = tokio::io::duplex(4096);
        let (_, mut rx) = hub.subscribe_with_backlog();

        let task = spawn_reader_task(reader, Arc::clone(&hub), lifecycle);
        writer.write_all(b"alpha\r\nbeta\ngamma").await.unwrap();
        writer.shutdown().await.unwrap();
        task.await.unwrap();

        let mut lines = Vec::new();
        let mut got_eof = None;
        while let Ok(evt) = rx.try_recv() {
            match evt {
                PipeEvent::Frame(f) => lines.push((f.seq, f.text.clone())),
                PipeEvent::Eof { total_frames } => got_eof = Some(total_frames),
            }
        }

        assert_eq!(
            lines,
            vec![
                (1, "alpha".to_owned()),
                (2, "beta".to_owned()),
                (3, "gamma".to_owned())
            ]
        );
        assert_eq!(got_eof, Some(3));
        assert!(hub.subscribe_with_backlog().0.eof);
    }

    #[tokio::test]
    async fn flushes_partial_line_on_timer_without_corrupting_split_utf8() {
        let hub = Arc::new(PipeHub::new(100, 64 * 1024));
        let lifecycle = test_lifecycle();
        let (mut writer, reader) = tokio::io::duplex(4096);
        let (_, mut rx) = hub.subscribe_with_backlog();

        let task = spawn_reader_task(reader, Arc::clone(&hub), lifecycle);

        // "progress: " followed by the first 2 bytes of 4-byte emoji "🚀" (F0 9F 9A 80).
        let rocket = "🚀".as_bytes();
        let mut first_half = Vec::from(&b"progress: "[..]);
        first_half.extend_from_slice(&rocket[..2]);
        writer.write_all(&first_half).await.unwrap();

        let evt1 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .expect("partial flush timeout")
            .unwrap();
        match evt1 {
            PipeEvent::Frame(f) => assert_eq!(f.text, "progress: "),
            PipeEvent::Eof { .. } => panic!("unexpected EOF"),
        }

        // Write remaining 2 bytes of "🚀" plus newline.
        let mut second_half = Vec::from(&rocket[2..]);
        second_half.extend_from_slice(b"\n");
        writer.write_all(&second_half).await.unwrap();

        let evt2 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .expect("second chunk timeout")
            .unwrap();
        match evt2 {
            PipeEvent::Frame(f) => assert_eq!(f.text, "🚀"),
            PipeEvent::Eof { .. } => panic!("unexpected EOF"),
        }

        writer.shutdown().await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn decodes_invalid_binary_bytes_lossily() {
        let hub = Arc::new(PipeHub::new(100, 64 * 1024));
        let lifecycle = test_lifecycle();
        let (mut writer, reader) = tokio::io::duplex(4096);

        let task = spawn_reader_task(reader, Arc::clone(&hub), lifecycle);
        writer
            .write_all(&[0xff, 0xfe, b' ', b'o', b'k', b'\n'])
            .await
            .unwrap();
        writer.shutdown().await.unwrap();
        task.await.unwrap();

        let (backlog, _) = hub.subscribe_with_backlog();
        assert_eq!(backlog.frames.len(), 1);
        assert!(backlog.frames[0].text.contains("ok"));
        assert!(backlog.frames[0].text.contains('\u{FFFD}'));
    }

    #[tokio::test]
    async fn caps_adversarial_newline_free_stream_and_recovers_on_newline() {
        let max_bytes = 64;
        let hub = Arc::new(PipeHub::new(10, max_bytes));
        let lifecycle = test_lifecycle();
        let (mut writer, reader) = tokio::io::duplex(64 * 1024);
        let (_, mut rx) = hub.subscribe_with_backlog();

        let task = spawn_reader_task(reader, Arc::clone(&hub), lifecycle);

        // Stream 10 KiB without a newline, then a newline and a normal line.
        let flood = vec![b'A'; 10 * 1024];
        writer.write_all(&flood).await.unwrap();
        writer.write_all(b"\nrecovered\n").await.unwrap();
        writer.shutdown().await.unwrap();
        task.await.unwrap();

        let mut observed = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if let PipeEvent::Frame(f) = evt {
                observed.push(f);
            }
        }
        assert_eq!(observed.len(), 2);
        assert!(observed[0].text.len() <= max_bytes);
        assert!(
            observed[0]
                .text
                .ends_with(crate::pipe::ring_buffer::TRUNCATED_SUFFIX)
        );
        assert_eq!(observed[1].text, "recovered");

        // Since frame 1 consumed the entire 64-byte budget, frame 2 evicted it from the ring buffer.
        let (backlog, _) = hub.subscribe_with_backlog();
        assert_eq!(backlog.frames.len(), 1);
        assert_eq!(backlog.frames[0].text, "recovered");
    }

    #[tokio::test]
    async fn handles_split_crlf_at_exact_line_cap_without_spurious_truncation() {
        let max_bytes = 5;
        let hub = Arc::new(PipeHub::new(10, max_bytes));
        let lifecycle = test_lifecycle();
        let (mut writer, reader) = tokio::io::duplex(1024);

        let task = spawn_reader_task(reader, Arc::clone(&hub), lifecycle);
        writer.write_all(b"abcd\r").await.unwrap();
        tokio::task::yield_now().await;
        writer.write_all(b"\n").await.unwrap();
        writer.shutdown().await.unwrap();
        task.await.unwrap();

        let (backlog, _) = hub.subscribe_with_backlog();
        assert_eq!(backlog.frames.len(), 1);
        assert_eq!(backlog.frames[0].text, "abcd");
    }

    #[tokio::test]
    async fn exits_immediately_on_cancel_while_stdin_open() {
        let hub = Arc::new(PipeHub::new(10, 1024));
        let lifecycle = test_lifecycle();
        let (_writer, reader) = tokio::io::duplex(1024);

        let task = spawn_reader_task(reader, Arc::clone(&hub), lifecycle.clone());
        lifecycle.cancel_token().cancel();

        tokio::time::timeout(Duration::from_millis(250), task)
            .await
            .expect("reader task did not exit promptly on cancel")
            .unwrap();
    }

    #[test]
    fn clear_pending_shrinks_oversized_capacity_but_preserves_small_buffer() {
        let mut small = Vec::with_capacity(STDIN_READ_CHUNK_BYTES);
        small.extend_from_slice(b"abc");
        clear_pending(&mut small);
        assert!(small.is_empty());
        assert_eq!(small.capacity(), STDIN_READ_CHUNK_BYTES);

        let mut huge = Vec::with_capacity(STDIN_READ_CHUNK_BYTES * 8);
        huge.extend_from_slice(b"big line");
        clear_pending(&mut huge);
        assert!(huge.is_empty());
        assert!(huge.capacity() <= STDIN_READ_CHUNK_BYTES * 4);
    }

    #[tokio::test]
    async fn pump_blocking_reader_retries_eintr_and_delivers_payload() {
        struct EintrThenData {
            step: u8,
        }

        impl io::Read for EintrThenData {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.step {
                    0 => {
                        self.step = 1;
                        Err(io::Error::from(io::ErrorKind::Interrupted))
                    }
                    1 => {
                        self.step = 2;
                        let data = b"after eintr\n";
                        buf[..data.len()].copy_from_slice(data);
                        Ok(data.len())
                    }
                    _ => Ok(0),
                }
            }
        }

        let hub = Arc::new(PipeHub::new(10, 1024));
        let lifecycle = test_lifecycle();
        let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(4);

        let reader_thread = std::thread::spawn(move || {
            pump_blocking_reader(EintrThenData { step: 0 }, &tx);
        });

        let task = spawn_reader_task(ChannelAsyncRead::new(rx), Arc::clone(&hub), lifecycle);
        task.await.unwrap();
        reader_thread.join().unwrap();

        let (backlog, _) = hub.subscribe_with_backlog();
        assert!(backlog.eof);
        assert_eq!(backlog.frames.len(), 1);
        assert_eq!(backlog.frames[0].text, "after eintr");
    }

    #[test]
    fn oversized_multibyte_utf8_line_emits_truncation_marker_not_bang() {
        let hub = PipeHub::new(4, 32);
        let mut pending = Vec::new();
        let mut discarding = false;
        let mut saw_trailing_cr = false;
        // 30 ASCII bytes + 3-byte UTF-8 char '✓' crosses cap=32 mid-rune.
        let mut input = vec![b'a'; 30];
        input.extend_from_slice("✓tail\n".as_bytes());
        process_chunk(
            &input,
            &mut pending,
            &mut discarding,
            &mut saw_trailing_cr,
            32,
            &hub,
        );

        let (backlog, _) = hub.subscribe_with_backlog();
        assert_eq!(backlog.frames.len(), 1);
        let text = &backlog.frames[0].text;
        assert!(
            text.ends_with(crate::pipe::TRUNCATED_SUFFIX),
            "expected truncation marker, got: {text:?}"
        );
        assert!(!text.contains('\u{FFFD}'));
        assert!(!text.ends_with('!'));
    }

    #[test]
    fn multichunk_truncation_strips_dangling_incomplete_utf8_lead_bytes() {
        let hub = PipeHub::new(4, 32);
        let mut pending = Vec::new();
        let mut discarding = false;
        let mut saw_trailing_cr = false;
        let rocket = "🚀".as_bytes(); // 4-byte UTF-8

        // First chunk leaves 30 ASCII bytes + first 2 bytes of '🚀' inside pending (len == 32 == cap).
        let mut chunk1 = vec![b'b'; 30];
        chunk1.extend_from_slice(&rocket[..2]);
        process_chunk(
            &chunk1,
            &mut pending,
            &mut discarding,
            &mut saw_trailing_cr,
            32,
            &hub,
        );

        // Second chunk overflows remaining_cap == 0 without newline.
        process_chunk(
            &rocket[2..],
            &mut pending,
            &mut discarding,
            &mut saw_trailing_cr,
            32,
            &hub,
        );

        let (backlog, _) = hub.subscribe_with_backlog();
        assert_eq!(backlog.frames.len(), 1);
        let text = &backlog.frames[0].text;
        assert!(text.ends_with(crate::pipe::TRUNCATED_SUFFIX));
        assert!(
            !text.contains('\u{FFFD}'),
            "expected no replacement char from dangling lead bytes, got: {text:?}"
        );
    }
}
