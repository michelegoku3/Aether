//! Save-folder path normalization and OS file-manager helpers.

use std::path::{Path, PathBuf};

/// it can be mapped to a concrete directory on disk.
fn strip_glob_segments(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    let mut kept: Vec<&str> = Vec::new();
    for segment in normalized.split('/') {
        if segment.contains('*') || segment.contains('?') {
            break;
        }
        kept.push(segment);
    }
    let joined = kept.join("/");
    let clean = joined.trim_end_matches('/');
    if clean.is_empty() {
        return None;
    }
    // Preserve Windows drive root (e.g. "C:" -> "C:/").
    let final_str = if clean.len() == 2 && clean.ends_with(':') {
        format!("{clean}/")
    } else {
        clean.to_string()
    };
    Some(PathBuf::from(final_str))
}

/// Picks the best existing directory to open for a game's resolved save paths:
/// first existing directory (or parent of an existing file), falling back to the
/// nearest existing ancestor of the first resolved path.
pub(crate) fn pick_openable_save_folder(paths: &[String]) -> Option<PathBuf> {
    let mut first_candidate: Option<PathBuf> = None;

    for raw in paths {
        let Some(candidate) = strip_glob_segments(raw) else {
            continue;
        };
        if first_candidate.is_none() {
            first_candidate = Some(candidate.clone());
        }
        if candidate.is_dir() {
            return Some(candidate);
        }
        if candidate.is_file() {
            if let Some(parent) = candidate.parent() {
                if parent.is_dir() {
                    return Some(parent.to_path_buf());
                }
            }
        }
    }

    if let Some(first) = first_candidate {
        for ancestor in first.ancestors() {
            if ancestor.is_dir() {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    None
}

pub(crate) fn open_save_folder_in_explorer(folder: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer")
            .arg(folder)
            .creation_flags(crate::util::process::CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to open save folder: {e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(folder)
            .spawn()
            .map_err(|e| format!("Failed to open save folder: {e}"))?;
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(folder)
            .spawn()
            .map_err(|e| format!("Failed to open save folder: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn pick_openable_save_folder_prefers_existing_dir_handles_globs_and_falls_back_to_ancestor() {
        let tmp = TempDir::new().unwrap();
        let existing_dir = tmp.path().join("Studio").join("Game");
        fs::create_dir_all(&existing_dir).unwrap();
        let save_file = existing_dir.join("slot0.sav");
        fs::write(&save_file, b"save").unwrap();

        let missing_dir = tmp.path().join("Studio").join("NotCreatedYet").join("Deep");

        // Picks first existing directory even when an earlier entry does not exist yet.
        let picked = pick_openable_save_folder(&[
            missing_dir.to_string_lossy().to_string(),
            format!("{}/**/*.sav", existing_dir.to_string_lossy()),
        ]);
        assert_eq!(picked.as_deref(), Some(existing_dir.as_path()));

        // File path resolves to its parent directory.
        let from_file = pick_openable_save_folder(&[save_file.to_string_lossy().to_string()]);
        assert_eq!(from_file.as_deref(), Some(existing_dir.as_path()));

        // Missing path falls back to the nearest existing ancestor.
        let fallback = pick_openable_save_folder(&[missing_dir.to_string_lossy().to_string()]);
        assert_eq!(
            fallback.as_deref(),
            Some(tmp.path().join("Studio").as_path())
        );

        // Empty list returns None.
        assert_eq!(pick_openable_save_folder(&[]), None);
    }
}
