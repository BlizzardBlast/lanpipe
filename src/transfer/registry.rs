use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rand::TryRngCore;
use rand::rngs::OsRng;
use serde::Serialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::transfer::path_guard::STAGING_DIR_NAME;

pub const MAX_DIR_WALK_DEPTH: usize = 64;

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
    pub item_count: Option<u64>,
    pub mime: String,
    pub modified_at: Option<OffsetDateTime>,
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
    pub name: String,
    pub rel_path: String,
    pub size: u64,
    pub uploaded_by: String,
    pub completed_at: String,
}

/// Maps opaque random `ResourceId`s to canonical host paths (`SEC-2`).
#[derive(Debug, Default)]
pub struct ResourceRegistry {
    entries: Vec<ResourceEntry>,
    by_id: HashMap<String, usize>,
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
            let (kind, size, item_count, mime) = if metadata.is_dir() {
                let count = count_safe_directory_files(&canonical_path);
                (
                    ResourceKind::Directory,
                    None,
                    Some(count),
                    "application/zip".to_owned(),
                )
            } else {
                let mime = mime_guess::from_path(&canonical_path)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_owned();
                (ResourceKind::File, Some(metadata.len()), None, mime)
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
                item_count,
                mime,
                modified_at,
            });
        }

        Ok(Self { entries, by_id })
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ResourceEntry> {
        self.by_id.get(id).and_then(|&idx| self.entries.get(idx))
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
    for _ in 0..8 {
        let mut bytes = [0u8; 16];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|e| io::Error::other(format!("OS CSPRNG failure: {e}")))?;

        let mut id = String::with_capacity(18);
        id.push_str("r_");
        for b in bytes {
            id.push(BASE62_ALPHABET[usize::from(b) % BASE62_ALPHABET.len()] as char);
        }
        if !existing.contains_key(&id) {
            return Ok(id);
        }
    }
    Err(io::Error::other(
        "failed to generate unique opaque ResourceId",
    ))
}

/// Counts safe files inside a canonical directory iteratively, skipping directory symlinks
/// and any file symlinks escaping `canonical_root` (`SEC-3` step 7).
fn count_safe_directory_files(canonical_root: &Path) -> u64 {
    let mut count: u64 = 0;
    let mut stack: Vec<(PathBuf, usize)> = vec![(canonical_root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let name = entry.file_name();
            if name
                .to_string_lossy()
                .eq_ignore_ascii_case(STAGING_DIR_NAME)
            {
                continue;
            }
            let path = entry.path();
            let Ok(sym_meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let file_type = sym_meta.file_type();
            if file_type.is_symlink() {
                if let Ok(target) = fs::canonicalize(&path)
                    && target.starts_with(canonical_root)
                    && fs::metadata(&target).is_ok_and(|m| m.is_file())
                {
                    count = count.saturating_add(1);
                }
            } else if file_type.is_dir() {
                if depth < MAX_DIR_WALK_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if file_type.is_file() {
                count = count.saturating_add(1);
            }
        }
    }

    count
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
}
