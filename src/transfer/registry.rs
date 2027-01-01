use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use parking_lot::RwLock;
use rand::TryRngCore;
use rand::rngs::OsRng;
use serde::Serialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::transfer::path_guard::{STAGING_DIR_NAME, is_symlink_or_junction};

pub const MAX_DIR_WALK_DEPTH: usize = 64;
pub const MAX_RECEIVED_RESOURCES: usize = 1000;

const BASE62_ALPHABET: &[u8; 62] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceKind {
    File,
    Directory,
}

#[derive(Debug, Clone)]
pub struct ResourceEntry {
    pub id: String,
    pub name: String,
    pub kind: ResourceKind,
    pub canonical_path: PathBuf,
    pub size: Option<u64>,
    pub total_bytes: Option<u64>,
    pub item_count: Option<u64>,
    pub mime: String,
    pub modified_at: Option<OffsetDateTime>,
    pub force_zip64: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResourceDescriptor {
    pub id: String,
    pub name: String,
    pub kind: ResourceKind,
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_count: Option<u64>,
    pub mime: String,
    pub modified_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReceivedFileRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub rel_path: String,
    pub size: u64,
    pub uploaded_by: String,
    pub completed_at: String,
}

#[derive(Debug, Default)]
struct ReceivedResourceIndex {
    order: VecDeque<String>,
    entries: HashMap<String, ResourceEntry>,
}

/// Maps opaque random `ResourceId`s to canonical host paths (`SEC-2`).
#[derive(Debug, Default)]
pub struct ResourceRegistry {
    entries: Vec<ResourceEntry>,
    by_id: HashMap<String, usize>,
    received: RwLock<ReceivedResourceIndex>,
}

/// Returns `true` if `target` inside `canonical_root` passes through any `.lanpipe-staging` segment.
pub(crate) fn target_enters_staging_dir(canonical_root: &Path, target: &Path) -> bool {
    let Ok(rel) = target.strip_prefix(canonical_root) else {
        return true;
    };
    rel.components().any(|c| {
        c.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(STAGING_DIR_NAME)
    })
}

impl ResourceRegistry {
    /// Builds a registry from explicit CLI paths (zero paths -> empty registry; never exposes `$PWD`).
    pub fn from_paths(paths: &[PathBuf]) -> io::Result<Self> {
        let mut entries = Vec::with_capacity(paths.len());
        let mut by_id = HashMap::with_capacity(paths.len());

        for raw_path in paths {
            let canonical_path = fs::canonicalize(raw_path)?;
            let metadata = fs::metadata(&canonical_path)?;
            let name = canonical_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "shared".to_owned());

            let modified_at = metadata.modified().ok().map(OffsetDateTime::from);
            let (kind, size, total_bytes, item_count, mime) = if metadata.is_dir() {
                let (count, est_bytes) = count_safe_directory_stats(&canonical_path);
                (
                    ResourceKind::Directory,
                    None,
                    Some(est_bytes),
                    Some(count),
                    "application/zip".to_owned(),
                )
            } else if metadata.is_file() {
                let file_len = metadata.len();
                let mime = mime_guess::from_path(&canonical_path)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_owned();
                (
                    ResourceKind::File,
                    Some(file_len),
                    Some(file_len),
                    None,
                    mime,
                )
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "shared path '{}' must be a regular file or directory",
                        raw_path.display()
                    ),
                ));
            };

            let id = generate_unique_resource_id(&by_id)?;
            let idx = entries.len();
            by_id.insert(id.clone(), idx);
            entries.push(ResourceEntry {
                id,
                name,
                kind,
                canonical_path,
                size,
                total_bytes,
                item_count,
                mime,
                modified_at,
                force_zip64: Arc::new(AtomicBool::new(false)),
            });
        }

        Ok(Self {
            entries,
            by_id,
            received: RwLock::new(ReceivedResourceIndex::default()),
        })
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<ResourceEntry> {
        if let Some(entry) = self.by_id.get(id).and_then(|&idx| self.entries.get(idx)) {
            return Some(entry.clone());
        }
        self.received.read().entries.get(id).cloned()
    }

    /// Registers a completed drop upload under a fresh opaque `d_` `ResourceId` so peers can
    /// download it via `/api/files/{id}` without exposing arbitrary filesystem paths (`SEC-2`).
    /// Deduplicates any previous `d_` entry pointing to the same `canonical_path` (e.g. overwrite).
    pub fn register_received_file(
        &self,
        canonical_path: PathBuf,
        name: String,
        size: u64,
    ) -> io::Result<String> {
        self.register_received_file_with_cap(canonical_path, name, size, MAX_RECEIVED_RESOURCES)
    }

    fn register_received_file_with_cap(
        &self,
        canonical_path: PathBuf,
        name: String,
        size: u64,
        max_entries: usize,
    ) -> io::Result<String> {
        // Received uploads are untrusted bytes; force octet-stream instead of MIME guessing.
        let mime = "application/octet-stream".to_owned();
        let mut received = self.received.write();

        // Remove any stale `d_` entries targeting the exact same canonical path (`ConflictPolicy::Overwrite`).
        let stale_ids: Vec<String> = received
            .entries
            .iter()
            .filter(|(_, e)| paths_equal_for_platform(&e.canonical_path, &canonical_path))
            .map(|(k, _)| k.clone())
            .collect();
        for stale in stale_ids {
            received.entries.remove(&stale);
            received.order.retain(|item| item != &stale);
        }

        let id = generate_unique_id("d_", |candidate| {
            self.by_id.contains_key(candidate) || received.entries.contains_key(candidate)
        })?;
        while received.order.len() >= max_entries.max(1) {
            if let Some(oldest) = received.order.pop_front() {
                received.entries.remove(&oldest);
            } else {
                break;
            }
        }
        received.order.push_back(id.clone());
        received.entries.insert(
            id.clone(),
            ResourceEntry {
                id: id.clone(),
                name,
                kind: ResourceKind::File,
                canonical_path,
                size: Some(size),
                total_bytes: Some(size),
                item_count: None,
                mime,
                modified_at: Some(OffsetDateTime::now_utc()),
                force_zip64: Arc::new(AtomicBool::new(false)),
            },
        );
        Ok(id)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn list_descriptors(&self) -> Vec<ResourceDescriptor> {
        self.entries
            .iter()
            .map(|entry| ResourceDescriptor {
                id: entry.id.clone(),
                name: entry.name.clone(),
                kind: entry.kind,
                size: entry.size,
                item_count: entry.item_count,
                mime: entry.mime.clone(),
                modified_at: entry.modified_at.and_then(|dt| dt.format(&Rfc3339).ok()),
            })
            .collect()
    }
}

fn generate_unique_resource_id(existing: &HashMap<String, usize>) -> io::Result<String> {
    generate_unique_id("r_", |candidate| existing.contains_key(candidate))
}

fn generate_unique_id(prefix: &str, mut exists: impl FnMut(&str) -> bool) -> io::Result<String> {
    for _ in 0..8 {
        let mut id = String::with_capacity(prefix.len() + 16);
        id.push_str(prefix);
        let mut needed = 16usize;
        let mut buf = [0u8; 32];
        while needed > 0 {
            OsRng
                .try_fill_bytes(&mut buf)
                .map_err(|e| io::Error::other(format!("OS CSPRNG failure: {e}")))?;
            // Rejection sampling (`b < 248 = 62 * 4`) avoids modulo bias.
            for b in buf {
                if b < 248 {
                    id.push(BASE62_ALPHABET[usize::from(b) % BASE62_ALPHABET.len()] as char);
                    needed -= 1;
                    if needed == 0 {
                        break;
                    }
                }
            }
        }
        if !exists(&id) {
            return Ok(id);
        }
    }
    Err(io::Error::other(
        "failed to generate unique opaque ResourceId",
    ))
}

/// Counts safe files and total bytes inside a canonical directory iteratively, skipping
/// directory symlinks, `.lanpipe-staging`, and any file symlinks escaping root or entering staging.
fn count_safe_directory_stats(canonical_root: &Path) -> (u64, u64) {
    let mut count: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut stack: Vec<(PathBuf, usize)> = vec![(canonical_root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !crate::transfer::zip_stream::is_safe_zip_segment(&name) {
                continue;
            }
            let path = entry.path();
            let Ok(sym_meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let file_type = sym_meta.file_type();
            if is_symlink_or_junction(&sym_meta) {
                if let Ok(target) = fs::canonicalize(&path)
                    && target.starts_with(canonical_root)
                    && !target_enters_staging_dir(canonical_root, &target)
                    && let Ok(meta) = fs::metadata(&target)
                    && meta.is_file()
                {
                    count = count.saturating_add(1);
                    total_bytes = total_bytes.saturating_add(meta.len());
                }
            } else if file_type.is_dir() {
                if depth < MAX_DIR_WALK_DEPTH {
                    stack.push((path, depth + 1));
                } else {
                    tracing::warn!(
                        path = %path.display(),
                        depth = MAX_DIR_WALK_DEPTH,
                        "skipping directory exceeding max walk depth"
                    );
                }
            } else if file_type.is_file() {
                count = count.saturating_add(1);
                total_bytes = total_bytes.saturating_add(sym_meta.len());
            }
        }
    }

    (count, total_bytes)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn paths_equal_for_platform(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn paths_equal_for_platform(a: &Path, b: &Path) -> bool {
    a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_paths_produces_empty_registry_never_exposing_pwd() {
        let reg = ResourceRegistry::from_paths(&[]).unwrap();
        assert!(reg.is_empty());
        assert!(reg.list_descriptors().is_empty());
    }

    #[test]
    fn registers_files_and_directories_with_opaque_ids() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.txt");
        fs::write(&file, b"hello lanpipe").unwrap();
        let sub = dir.path().join("folder");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("a.txt"), b"one").unwrap();
        fs::write(sub.join("b.txt"), b"two").unwrap();

        let reg = ResourceRegistry::from_paths(&[file, sub]).unwrap();
        assert_eq!(reg.len(), 2);

        let list = reg.list_descriptors();
        assert!(list[0].id.starts_with("r_"));
        assert_eq!(list[0].id.len(), 18);
        assert_eq!(list[0].name, "report.txt");
        assert_eq!(list[0].kind, ResourceKind::File);
        assert_eq!(list[0].size, Some(13));
        assert_eq!(list[0].item_count, None);
        assert_eq!(list[0].mime, "text/plain");

        assert_eq!(list[1].name, "folder");
        assert_eq!(list[1].kind, ResourceKind::Directory);
        assert_eq!(list[1].size, None);
        assert_eq!(list[1].item_count, Some(2));
        assert_eq!(list[1].mime, "application/zip");
    }

    #[test]
    fn skips_lanpipe_staging_directory_in_counts() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("drop_and_send");
        let staging = shared.join(STAGING_DIR_NAME);
        fs::create_dir_all(&staging).unwrap();
        fs::write(shared.join("public.txt"), b"ok").unwrap();
        fs::write(staging.join("secret.part"), b"partial").unwrap();

        let reg = ResourceRegistry::from_paths(&[shared]).unwrap();
        let list = reg.list_descriptors();
        assert_eq!(list[0].item_count, Some(1));
    }

    #[test]
    fn registers_received_files_with_opaque_ids_and_enforces_cap_and_overwrite_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let reg = ResourceRegistry::from_paths(&[]).unwrap();
        let mut ids = Vec::new();
        for i in 0..4 {
            let path = dir.path().join(format!("drop-{i}.txt"));
            fs::write(&path, format!("payload-{i}")).unwrap();
            let id = reg
                .register_received_file_with_cap(path, format!("drop-{i}.txt"), 9, 2)
                .unwrap();
            assert!(id.starts_with("d_"));
            assert_eq!(id.len(), 18);
            ids.push(id);
        }
        // Received files must not leak into CLI-shared descriptors.
        assert!(reg.list_descriptors().is_empty());
        // Oldest entries are evicted once cap is exceeded.
        assert!(reg.get(&ids[0]).is_none());
        assert!(reg.get(&ids[1]).is_none());
        assert_eq!(reg.get(&ids[2]).unwrap().name, "drop-2.txt");
        assert_eq!(reg.get(&ids[3]).unwrap().name, "drop-3.txt");

        // Re-registering the same canonical path replaces the previous `d_` entry.
        let same_path = dir.path().join("drop-2.txt");
        let new_id = reg
            .register_received_file_with_cap(same_path, "drop-2.txt".to_owned(), 42, 2)
            .unwrap();
        assert!(reg.get(&ids[2]).is_none());
        assert_eq!(reg.get(&new_id).unwrap().size, Some(42));
    }
}
