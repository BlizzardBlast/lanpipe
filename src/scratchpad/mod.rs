use std::collections::VecDeque;
use std::sync::Arc;

use parking_lot::RwLock;
use serde::Serialize;
use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use tokio::sync::broadcast;

use crate::cli::MAX_SCRATCHPAD_ITEM_BYTES;
use crate::state::ServerEvent;

pub const MAX_SCRATCHPAD_ITEMS: usize = 500;
pub const MAX_SCRATCHPAD_TOTAL_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScratchItem {
    pub id: String,
    pub text: String,
    pub author: String,
    pub ts: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScratchpadError {
    #[error("Scratchpad note cannot be empty.")]
    Empty,
    #[error("Scratchpad note exceeds maximum size of {0} bytes.")]
    PayloadTooLarge(usize),
}

/// Strictly volatile, memory-bounded scratchpad store (`FR-5.1`, `FR-5.3`).
#[derive(Clone)]
pub struct ScratchpadStore {
    inner: Arc<RwLock<ScratchpadInner>>,
    max_items: usize,
    max_total_bytes: usize,
    max_item_bytes: usize,
}

struct ScratchpadInner {
    items: VecDeque<ScratchItem>,
    total_bytes: usize,
    next_seq: u64,
}

impl Default for ScratchpadStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ScratchpadStore {
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(
            MAX_SCRATCHPAD_ITEMS,
            MAX_SCRATCHPAD_TOTAL_BYTES,
            MAX_SCRATCHPAD_ITEM_BYTES,
        )
    }

    #[must_use]
    pub fn with_limits(max_items: usize, max_total_bytes: usize, max_item_bytes: usize) -> Self {
        let max_items = max_items.max(1);
        let max_total_bytes = max_total_bytes.max(1);
        let max_item_bytes = max_item_bytes.max(1).min(max_total_bytes);
        Self {
            inner: Arc::new(RwLock::new(ScratchpadInner {
                items: VecDeque::new(),
                total_bytes: 0,
                next_seq: 1,
            })),
            max_items,
            max_total_bytes,
            max_item_bytes,
        }
    }

    pub fn add(&self, text: &str, author: &str) -> Result<ScratchItem, ScratchpadError> {
        self.add_inner(text, author, None)
    }

    /// Adds an item and broadcasts `ServerEvent::ScratchpadAdded` while holding the write lock,
    /// guaranteeing broadcast order matches store order across concurrent peers.
    pub fn add_and_broadcast(
        &self,
        text: &str,
        author: &str,
        events: &broadcast::Sender<ServerEvent>,
    ) -> Result<ScratchItem, ScratchpadError> {
        self.add_inner(text, author, Some(events))
    }

    fn add_inner(
        &self,
        text: &str,
        author: &str,
        events: Option<&broadcast::Sender<ServerEvent>>,
    ) -> Result<ScratchItem, ScratchpadError> {
        if text.trim().is_empty() {
            return Err(ScratchpadError::Empty);
        }
        let item_bytes = text.len();
        if item_bytes > self.max_item_bytes {
            return Err(ScratchpadError::PayloadTooLarge(self.max_item_bytes));
        }

        let ts = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned());

        let mut guard = self.inner.write();
        while guard.items.len() >= self.max_items
            || guard.total_bytes.saturating_add(item_bytes) > self.max_total_bytes
        {
            match guard.items.pop_front() {
                Some(evicted) => {
                    guard.total_bytes = guard.total_bytes.saturating_sub(evicted.text.len());
                }
                None => break,
            }
        }

        let seq = guard.next_seq;
        guard.next_seq = guard.next_seq.saturating_add(1);
        let item = ScratchItem {
            id: format!("s_{seq:02}"),
            text: text.to_owned(),
            author: author.to_owned(),
            ts,
        };
        guard.total_bytes = guard.total_bytes.saturating_add(item_bytes);
        guard.items.push_back(item.clone());
        if let Some(tx) = events {
            let _ = tx.send(ServerEvent::ScratchpadAdded { item: item.clone() });
        }
        Ok(item)
    }

    pub fn delete(&self, id: &str) -> bool {
        self.delete_inner(id, None)
    }

    /// Deletes an item and broadcasts `ServerEvent::ScratchpadDeleted` while holding the write lock.
    pub fn delete_and_broadcast(&self, id: &str, events: &broadcast::Sender<ServerEvent>) -> bool {
        self.delete_inner(id, Some(events))
    }

    fn delete_inner(&self, id: &str, events: Option<&broadcast::Sender<ServerEvent>>) -> bool {
        let mut guard = self.inner.write();
        if let Some(pos) = guard.items.iter().position(|item| item.id == id)
            && let Some(removed) = guard.items.remove(pos)
        {
            guard.total_bytes = guard.total_bytes.saturating_sub(removed.text.len());
            if let Some(tx) = events {
                let _ = tx.send(ServerEvent::ScratchpadDeleted { id: id.to_owned() });
            }
            return true;
        }
        false
    }

    /// Atomically subscribes to `events` and snapshots items under the same read lock so
    /// new WebSocket clients never see out-of-order or duplicate add/delete events.
    #[must_use]
    pub fn subscribe_with_snapshot(
        &self,
        events: &broadcast::Sender<ServerEvent>,
    ) -> (Vec<ScratchItem>, broadcast::Receiver<ServerEvent>) {
        let guard = self.inner.read();
        let rx = events.subscribe();
        let items = guard.items.iter().cloned().collect();
        (items, rx)
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<ScratchItem> {
        self.inner.read().items.iter().cloned().collect()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.read().items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.read().items.is_empty()
    }

    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.inner.read().total_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_oversized_notes() {
        let store = ScratchpadStore::new();
        assert_eq!(store.add("   \n\t ", "Host"), Err(ScratchpadError::Empty));
        let too_big = "a".repeat(MAX_SCRATCHPAD_ITEM_BYTES + 1);
        assert_eq!(
            store.add(&too_big, "Host"),
            Err(ScratchpadError::PayloadTooLarge(MAX_SCRATCHPAD_ITEM_BYTES))
        );
        let exact = "b".repeat(MAX_SCRATCHPAD_ITEM_BYTES);
        assert!(store.add(&exact, "Host").is_ok());
    }

    #[test]
    fn evicts_oldest_items_on_count_and_byte_caps() {
        let store = ScratchpadStore::with_limits(3, 100, 64);
        let a = store.add("first", "Host").unwrap();
        let _b = store.add("second", "Host").unwrap();
        let _c = store.add("third", "Host").unwrap();
        let _d = store.add("fourth", "Host").unwrap();

        let snap = store.snapshot();
        assert_eq!(snap.len(), 3);
        assert!(!snap.iter().any(|i| i.id == a.id));

        // Byte-cap eviction
        let byte_store = ScratchpadStore::with_limits(500, 10, 10);
        let x = byte_store.add("123456", "Host").unwrap();
        let _y = byte_store.add("abcdef", "Host").unwrap();
        let snap2 = byte_store.snapshot();
        assert_eq!(snap2.len(), 1);
        assert_ne!(snap2[0].id, x.id);
        assert_eq!(byte_store.total_bytes(), 6);
    }

    #[test]
    fn delete_updates_len_and_total_bytes() {
        let store = ScratchpadStore::new();
        let item = store.add("hello", "iPhone Safari").unwrap();
        assert_eq!(store.len(), 1);
        assert_eq!(store.total_bytes(), 5);
        assert!(store.delete(&item.id));
        assert!(!store.delete(&item.id));
        assert!(store.is_empty());
        assert_eq!(store.total_bytes(), 0);
    }
}
