use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Arc;

use serde::{Serialize, Serializer};

pub const TRUNCATED_SUFFIX: &str = "… [truncated]";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PipeFrame {
    pub seq: u64,
    pub ts_ms: i64,
    pub text: String,
}

/// Reference-counted [`PipeFrame`] wrapper that serializes transparently without
/// requiring `serde`'s `rc` feature or deep-cloning log line buffers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedPipeFrame(pub Arc<PipeFrame>);

impl SharedPipeFrame {
    #[must_use]
    pub fn new(frame: PipeFrame) -> Self {
        Self(Arc::new(frame))
    }
}

impl Deref for SharedPipeFrame {
    type Target = PipeFrame;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Serialize for SharedPipeFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.as_ref().serialize(serializer)
    }
}

#[derive(Debug, Clone)]
pub struct PipeBacklog {
    pub frames: Vec<SharedPipeFrame>,
    pub last_seq: u64,
    pub total_frames: u64,
    pub eof: bool,
}

/// Bounded in-memory FIFO ring buffer retaining the most recent piped frames
/// up to both `max_lines` and `max_bytes`.
#[derive(Debug)]
pub struct PipeRingBuffer {
    frames: VecDeque<SharedPipeFrame>,
    max_lines: usize,
    max_bytes: usize,
    current_bytes: usize,
    next_seq: u64,
    total_frames: u64,
    eof: bool,
}

impl PipeRingBuffer {
    #[must_use]
    pub fn new(max_lines: usize, max_bytes: usize) -> Self {
        let max_lines = max_lines.max(1);
        let max_bytes = max_bytes.max(1);
        Self {
            frames: VecDeque::with_capacity(max_lines.min(1024)),
            max_lines,
            max_bytes,
            current_bytes: 0,
            next_seq: 1,
            total_frames: 0,
            eof: false,
        }
    }

    pub fn push(&mut self, text: String, ts_ms: i64) -> SharedPipeFrame {
        let text = truncate_to_max_bytes(text, self.max_bytes);
        self.push_pretruncated(text, ts_ms)
    }

    /// Pushes a line already truncated by the caller, ensuring `TRUNCATED_SUFFIX` is
    /// appended whenever `max_bytes` allows it (never relying on sentinel characters).
    pub fn push_truncated(&mut self, text: String, ts_ms: i64) -> SharedPipeFrame {
        let text = append_truncated_suffix(text, self.max_bytes);
        self.push_pretruncated(text, ts_ms)
    }

    fn push_pretruncated(&mut self, text: String, ts_ms: i64) -> SharedPipeFrame {
        let frame_bytes = text.len();

        while !self.frames.is_empty()
            && (self.frames.len() >= self.max_lines
                || self.current_bytes.saturating_add(frame_bytes) > self.max_bytes)
        {
            if let Some(evicted) = self.frames.pop_front() {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.text.len());
            }
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.total_frames = self.total_frames.saturating_add(1);

        let frame = SharedPipeFrame::new(PipeFrame { seq, ts_ms, text });
        self.current_bytes = self.current_bytes.saturating_add(frame_bytes);
        self.frames.push_back(frame.clone());
        frame
    }

    /// Marks the stream as having reached EOF, returning `Some(total_frames)` on the
    /// first transition and `None` on subsequent calls.
    pub fn mark_eof(&mut self) -> Option<u64> {
        if self.eof {
            return None;
        }
        self.eof = true;
        Some(self.total_frames)
    }

    #[must_use]
    pub fn snapshot(&self) -> PipeBacklog {
        PipeBacklog {
            frames: self.frames.iter().cloned().collect(),
            last_seq: self.total_frames,
            total_frames: self.total_frames,
            eof: self.eof,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    #[must_use]
    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    #[must_use]
    pub fn max_lines(&self) -> usize {
        self.max_lines
    }

    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[must_use]
    pub fn is_eof(&self) -> bool {
        self.eof
    }

    #[must_use]
    pub fn total_frames(&self) -> u64 {
        self.total_frames
    }
}

/// MSRV 1.88-compatible `floor_char_boundary` (`str::floor_char_boundary` was stabilized in 1.91).
#[must_use]
fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut idx = max_bytes.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[must_use]
fn truncate_to_max_bytes(text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    append_truncated_suffix(text, max_bytes)
}

#[must_use]
fn append_truncated_suffix(mut text: String, max_bytes: usize) -> String {
    if max_bytes > TRUNCATED_SUFFIX.len() {
        let cut = floor_char_boundary(&text, max_bytes - TRUNCATED_SUFFIX.len());
        text.truncate(cut);
        text.push_str(TRUNCATED_SUFFIX);
        text.shrink_to_fit();
        text
    } else {
        let cut = floor_char_boundary(&text, max_bytes);
        text.truncate(cut);
        text.shrink_to_fit();
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_oldest_when_line_cap_reached() {
        let mut buf = PipeRingBuffer::new(3, 1024);
        let f1 = buf.push("one".to_owned(), 1);
        let f2 = buf.push("two".to_owned(), 2);
        let f3 = buf.push("three".to_owned(), 3);
        let f4 = buf.push("four".to_owned(), 4);

        assert_eq!(f1.seq, 1);
        assert_eq!(f2.seq, 2);
        assert_eq!(f3.seq, 3);
        assert_eq!(f4.seq, 4);
        assert_eq!(buf.len(), 3);
        assert_eq!(buf.total_frames(), 4);

        let snap = buf.snapshot();
        assert_eq!(snap.last_seq, 4);
        assert_eq!(
            snap.frames
                .iter()
                .map(|f| f.text.as_str())
                .collect::<Vec<_>>(),
            vec!["two", "three", "four"]
        );
        assert_eq!(
            buf.current_bytes(),
            "two".len() + "three".len() + "four".len()
        );
    }

    #[test]
    fn evicts_multiple_lines_to_honor_byte_cap_and_exact_boundary() {
        let mut buf = PipeRingBuffer::new(10, 10);
        buf.push("aaaaa".to_owned(), 1);
        buf.push("bbbbb".to_owned(), 2);
        assert_eq!(buf.current_bytes(), 10);
        assert_eq!(buf.len(), 2);

        buf.push("cccccc".to_owned(), 3);
        assert_eq!(buf.len(), 1);
        assert_eq!(buf.current_bytes(), 6);
        assert_eq!(buf.snapshot().frames[0].text, "cccccc");
    }

    #[test]
    fn truncates_oversized_multibyte_utf8_safely() {
        let max_bytes = 24;
        let mut buf = PipeRingBuffer::new(5, max_bytes);
        // 4-byte emoji repeated so any cut must land cleanly on a char boundary.
        let line = "🚀".repeat(12);
        let frame = buf.push(line, 100);

        assert!(frame.text.len() <= max_bytes);
        assert!(frame.text.ends_with(TRUNCATED_SUFFIX));
        assert_eq!(buf.current_bytes(), frame.text.len());
    }

    #[test]
    fn truncates_cleanly_when_max_bytes_smaller_than_suffix() {
        let max_bytes = 5;
        let mut buf = PipeRingBuffer::new(5, max_bytes);
        let frame = buf.push("hello world".to_owned(), 1);
        assert!(frame.text.len() <= max_bytes);
        assert_eq!(frame.text, "hello");

        // Multi-byte emoji with 5-byte cap fits one 4-byte char.
        let frame2 = buf.push("🚀🚀".to_owned(), 2);
        assert_eq!(frame2.text, "🚀");
        assert!(frame2.text.len() <= max_bytes);
    }

    #[test]
    fn mark_eof_is_idempotent_and_reflected_in_snapshot() {
        let mut buf = PipeRingBuffer::new(10, 1024);
        buf.push("line 1".to_owned(), 10);
        assert!(!buf.is_eof());
        assert_eq!(buf.mark_eof(), Some(1));
        assert!(buf.is_eof());
        assert_eq!(buf.mark_eof(), None);

        let snap = buf.snapshot();
        assert!(snap.eof);
        assert_eq!(snap.last_seq, 1);
        assert_eq!(snap.total_frames, 1);
    }

    #[test]
    fn shared_pipe_frame_serializes_flat_json() {
        let frame = SharedPipeFrame::new(PipeFrame {
            seq: 7,
            ts_ms: 1_765_941_200_123,
            text: "build ok".to_owned(),
        });
        let json = serde_json::to_value(&frame).expect("serialize frame");
        assert_eq!(
            json,
            serde_json::json!({
                "seq": 7,
                "ts_ms": 1_765_941_200_123_i64,
                "text": "build ok"
            })
        );
    }
}
