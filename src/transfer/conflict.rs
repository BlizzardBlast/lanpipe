use std::io;
use std::path::{Path, PathBuf};

use crate::cli::ConflictPolicy;
use crate::error::AppError;
use crate::transfer::path_guard::{MAX_SEGMENT_BYTES, SanitizedRelPath};

const MAX_RENAME_ATTEMPTS: u32 = 10_000;

pub(crate) async fn resolve_conflict_path(
    canonical_drop_root: &Path,
    parent_dir: &Path,
    rel: &SanitizedRelPath,
    policy: ConflictPolicy,
) -> Result<PathBuf, AppError> {
    let file_name = rel.file_name();
    let initial_candidate = parent_dir.join(file_name);

    match policy {
        ConflictPolicy::Reject => match tokio::fs::symlink_metadata(&initial_candidate).await {
            Ok(_) => Err(AppError::ConflictPolicyReject(format!(
                "File '{}' already exists and conflict policy is set to reject.",
                rel.as_str()
            ))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(initial_candidate),
            Err(err) => Err(AppError::Internal(format!(
                "failed to inspect destination metadata: {err}"
            ))),
        },
        ConflictPolicy::Overwrite => match tokio::fs::symlink_metadata(&initial_candidate).await {
            Ok(meta) => {
                if crate::transfer::path_guard::is_symlink_or_junction(&meta) {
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
            match tokio::fs::symlink_metadata(&initial_candidate).await {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Ok(initial_candidate);
                }
                Ok(_) => {}
                Err(err) => {
                    return Err(AppError::Internal(format!(
                        "failed to inspect destination metadata: {err}"
                    )));
                }
            }

            for index in 1..=MAX_RENAME_ATTEMPTS {
                let candidate_name = format_rename_candidate(file_name, index);
                let candidate_path = parent_dir.join(&candidate_name);
                match tokio::fs::symlink_metadata(&candidate_path).await {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        return Ok(candidate_path);
                    }
                    Ok(_) => continue,
                    Err(err) => {
                        return Err(AppError::Internal(format!(
                            "failed to inspect rename candidate metadata: {err}"
                        )));
                    }
                }
            }

            Err(AppError::ConflictPolicyReject(format!(
                "Exhausted rename attempts for '{}'.",
                rel.as_str()
            )))
        }
    }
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
        if !truncated_stem.is_empty() {
            return format!("{truncated_stem}{suffix}{ext}");
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::path_guard::sanitize_relative_path;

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
}
