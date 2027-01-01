use std::io;
use std::path::{Path, PathBuf};

use crate::error::AppError;

pub const STAGING_DIR_NAME: &str = ".lanpipe-staging";
pub const MAX_REL_PATH_BYTES: usize = 1024;
pub const MAX_SEGMENT_BYTES: usize = 255;

/// A strictly validated relative upload path inside `<drop_root>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedRelPath {
    segments: Vec<String>,
    rel_path: PathBuf,
    display_path: String,
}

impl SanitizedRelPath {
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.rel_path
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.display_path
    }

    #[must_use]
    pub fn file_name(&self) -> &str {
        self.segments.last().map_or("", String::as_str)
    }

    #[must_use]
    pub fn segments(&self) -> &[String] {
        &self.segments
    }
}

/// Validates and normalizes an untrusted upload `relativePath` / `filename` (`SEC-3`).
pub fn sanitize_relative_path(raw: &str) -> Result<SanitizedRelPath, AppError> {
    if raw.is_empty() {
        return Err(AppError::BadPath(
            "Upload path must not be empty.".to_owned(),
        ));
    }
    if raw.len() > MAX_REL_PATH_BYTES {
        return Err(AppError::BadPath(format!(
            "Upload path exceeds maximum length of {MAX_REL_PATH_BYTES} bytes."
        )));
    }

    for ch in raw.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            )
        {
            return Err(AppError::BadPath(
                "Upload path contains invalid control or bidirectional formatting characters."
                    .to_owned(),
            ));
        }
    }

    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(AppError::BadPath(
            "Absolute upload paths are not allowed.".to_owned(),
        ));
    }

    if has_windows_drive_prefix(&normalized) {
        return Err(AppError::BadPath(
            "Drive-prefixed upload paths are not allowed.".to_owned(),
        ));
    }

    let mut segments = Vec::new();
    let mut rel_path = PathBuf::new();

    for segment in normalized.split('/') {
        validate_segment(segment)?;
        rel_path.push(segment);
        segments.push(segment.to_owned());
    }

    if segments.is_empty() {
        return Err(AppError::BadPath(
            "Upload path must not be empty.".to_owned(),
        ));
    }

    Ok(SanitizedRelPath {
        segments,
        rel_path,
        display_path: normalized,
    })
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn validate_segment(segment: &str) -> Result<(), AppError> {
    if segment.is_empty() {
        return Err(AppError::BadPath(
            "Upload path contains an empty segment.".to_owned(),
        ));
    }
    if segment.len() > MAX_SEGMENT_BYTES {
        return Err(AppError::BadPath(format!(
            "Path segment exceeds maximum length of {MAX_SEGMENT_BYTES} bytes."
        )));
    }
    if segment == "." || segment == ".." {
        return Err(AppError::BadPath(
            "Path traversal segments ('.' or '..') are not allowed.".to_owned(),
        ));
    }
    if segment.eq_ignore_ascii_case(STAGING_DIR_NAME) {
        return Err(AppError::BadPath(
            "Uploads targeting the internal staging directory are not allowed.".to_owned(),
        ));
    }
    if has_windows_drive_prefix(segment) {
        return Err(AppError::BadPath(
            "Drive-prefixed path segments are not allowed.".to_owned(),
        ));
    }
    #[cfg(windows)]
    if segment.contains(':') {
        return Err(AppError::BadPath(
            "Colons are not allowed in upload path segments on Windows.".to_owned(),
        ));
    }
    #[cfg(windows)]
    if segment
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(AppError::BadPath(
            "Characters < > \" | ? * are not allowed in upload filenames on Windows.".to_owned(),
        ));
    }
    if segment.ends_with(' ') || segment.ends_with('.') {
        return Err(AppError::BadPath(
            "Path segments must not end with spaces or dots.".to_owned(),
        ));
    }
    if is_windows_reserved_name(segment) {
        return Err(AppError::BadPath(format!(
            "Reserved device filename '{segment}' is not allowed."
        )));
    }

    Ok(())
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "CONIN$"
            | "CONOUT$"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "COM¹"
            | "COM²"
            | "COM³"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "LPT¹"
            | "LPT²"
            | "LPT³"
    )
}

/// Returns `true` if `meta` is a symbolic link or (on Windows) an NTFS directory junction.
///
/// Uses `FileType::is_symlink()`, which since Rust 1.62 detects both Windows symlinks
/// (`IO_REPARSE_TAG_SYMLINK`) and NTFS directory junctions (`IO_REPARSE_TAG_MOUNT_POINT`)
/// without false-positiving on cloud placeholder reparse points (OneDrive, iCloud, Dropbox).
pub(crate) fn is_symlink_or_junction(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Verifies an existing path component is neither a symlink/junction nor escaping `canonical_drop_root`.
async fn verify_existing_entry_containment(
    canonical_drop_root: &Path,
    current: &Path,
    must_be_dir: bool,
    meta: &std::fs::Metadata,
) -> Result<(), AppError> {
    if is_symlink_or_junction(meta) {
        return Err(AppError::BadPath(
            "Upload path traverses or targets a symbolic link.".to_owned(),
        ));
    }
    if must_be_dir && !meta.is_dir() {
        return Err(AppError::BadPath(
            "Upload parent path conflicts with an existing non-directory file.".to_owned(),
        ));
    }
    let canonical = tokio::fs::canonicalize(current)
        .await
        .map_err(|err| AppError::BadPath(format!("Failed to verify path containment: {err}")))?;
    if !canonical.starts_with(canonical_drop_root)
        || crate::transfer::registry::target_enters_staging_dir(canonical_drop_root, &canonical)
    {
        return Err(AppError::BadPath(
            "Upload path escapes the drop directory.".to_owned(),
        ));
    }
    Ok(())
}

/// Verifies every existing component along `rel` inside `canonical_drop_root` is NOT a symlink
/// and resolves strictly inside `canonical_drop_root` (`SEC-3` step 6).
pub async fn verify_no_symlink_escape(
    canonical_drop_root: &Path,
    rel: &SanitizedRelPath,
) -> Result<(), AppError> {
    let mut current = canonical_drop_root.to_path_buf();
    let last_idx = rel.segments.len().saturating_sub(1);

    for (idx, segment) in rel.segments.iter().enumerate() {
        current.push(segment);
        match tokio::fs::symlink_metadata(&current).await {
            Ok(meta) => {
                verify_existing_entry_containment(
                    canonical_drop_root,
                    &current,
                    idx < last_idx,
                    &meta,
                )
                .await?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(AppError::Internal(format!(
                    "failed to inspect upload path metadata: {err}"
                )));
            }
        }
    }

    Ok(())
}

/// Safely creates any missing parent directories under `canonical_drop_root`, checking each
/// component against symlinks and canonical containment.
pub async fn ensure_safe_parent_dirs(
    canonical_drop_root: &Path,
    rel: &SanitizedRelPath,
) -> Result<PathBuf, AppError> {
    let mut current = canonical_drop_root.to_path_buf();
    let parent_segments = &rel.segments[..rel.segments.len().saturating_sub(1)];

    for segment in parent_segments {
        current.push(segment);
        match tokio::fs::create_dir(&current).await {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(crate::transfer::tus::map_io_write_error(
                    "failed to create upload directory",
                    err,
                ));
            }
        }

        let meta = tokio::fs::symlink_metadata(&current).await.map_err(|err| {
            AppError::Internal(format!("failed to inspect upload parent directory: {err}"))
        })?;
        verify_existing_entry_containment(canonical_drop_root, &current, true, &meta).await?;
    }

    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_nested_and_unicode_paths() {
        let simple = sanitize_relative_path("report.pdf").unwrap();
        assert_eq!(simple.as_str(), "report.pdf");
        assert_eq!(simple.file_name(), "report.pdf");
        assert_eq!(simple.segments(), ["report.pdf"]);

        let nested = sanitize_relative_path("photos/2026/café shot.jpg").unwrap();
        assert_eq!(nested.as_str(), "photos/2026/café shot.jpg");
        assert_eq!(nested.file_name(), "café shot.jpg");
        assert_eq!(nested.segments(), ["photos", "2026", "café shot.jpg"]);

        let win_sep = sanitize_relative_path("docs\\2026\\notes.txt").unwrap();
        assert_eq!(win_sep.as_str(), "docs/2026/notes.txt");
        assert_eq!(win_sep.segments(), ["docs", "2026", "notes.txt"]);

        let dotfile = sanitize_relative_path(".env.local").unwrap();
        assert_eq!(dotfile.file_name(), ".env.local");
    }

    #[test]
    fn rejects_traversal_root_control_reserved_and_staging_vectors() {
        let bad_cases = [
            "",
            "/etc/passwd",
            "\\Windows\\System32\\cmd.exe",
            "../etc/passwd",
            "a/../../b",
            "..\\evil",
            "./notes.txt",
            "a/./b.txt",
            "a//b.txt",
            "folder/",
            "C:\\evil.txt",
            "c:foo.txt",
            "sub/D:evil.txt",
            "a/\0b.txt",
            "line\nbreak.txt",
            "bell\x07.txt",
            "del\x7f.txt",
            ".lanpipe-staging/evil.part",
            ".LANPIPE-STAGING/evil.part",
            "sub/.lanpipe-staging/x",
            "CON",
            "con.txt",
            "sub/NUL.tar.gz",
            "PRN",
            "AUX.log",
            "COM1",
            "com9.bin",
            "LPT1",
            "lpt9.txt",
            "CON .txt",
            "CONIN$",
            "CONOUT$",
            "COM¹.txt",
            "LPT³",
            "photo\u{202e}gnp.exe",
            "a\u{0085}b.txt",
            "dir/rtl\u{2066}name.txt",
            "trailing-dot.",
            "trailing-space ",
            "sub./file.txt",
        ];

        for case in bad_cases {
            assert!(
                sanitize_relative_path(case).is_err(),
                "expected rejection for path: {case:?}"
            );
        }

        // ZWJ emoji sequences must remain accepted.
        assert!(sanitize_relative_path("👨\u{200d}👩\u{200d}👧.png").is_ok());

        #[cfg(windows)]
        for win_bad in ["a?b.txt", "x<y", "a>b", "a\"b", "a|b", "a*b"] {
            assert!(
                sanitize_relative_path(win_bad).is_err(),
                "expected Windows rejection for path: {win_bad:?}"
            );
        }

        let too_long_segment = "a".repeat(MAX_SEGMENT_BYTES + 1);
        assert!(sanitize_relative_path(&too_long_segment).is_err());

        let seg = "a".repeat(200);
        let too_long_path = format!("{seg}/{seg}/{seg}/{seg}/{seg}/{seg}");
        assert!(too_long_path.len() > MAX_REL_PATH_BYTES);
        assert!(sanitize_relative_path(&too_long_path).is_err());
    }

    fn create_dir_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(target, link).is_ok()
        }
    }

    fn create_file_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
    }

    #[tokio::test]
    async fn rejects_symlink_ancestor_and_symlink_target() {
        let parent = tempfile::tempdir().unwrap();
        let outside = parent.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let outside_file = outside.join("secret.txt");
        std::fs::write(&outside_file, b"secret").unwrap();

        let drop_root = parent.path().join("drop");
        std::fs::create_dir_all(&drop_root).unwrap();
        let canonical_drop = std::fs::canonicalize(&drop_root).unwrap();

        let dir_link = canonical_drop.join("escape_dir");
        if create_dir_symlink(&outside, &dir_link) {
            let rel = sanitize_relative_path("escape_dir/pwn.txt").unwrap();
            let err = verify_no_symlink_escape(&canonical_drop, &rel)
                .await
                .unwrap_err();
            assert_eq!(err.code(), "BAD_PATH");
        }

        let file_link = canonical_drop.join("escape_file.txt");
        if create_file_symlink(&outside_file, &file_link) {
            let rel = sanitize_relative_path("escape_file.txt").unwrap();
            let err = verify_no_symlink_escape(&canonical_drop, &rel)
                .await
                .unwrap_err();
            assert_eq!(err.code(), "BAD_PATH");
        }
    }
}
