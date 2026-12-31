//! Transactional on-demand downloader and extractor for external tools.
//!
//! Guarantees:
//! - Per-tool async mutex prevents concurrent downloads/extractions of the same tool.
//! - Existing installation is untouched until download + SHA-256 verification +
//!   extraction + validation all succeed.
//! - Swap uses `.bak` + rollback so a locked file or crash never leaves a half-written tool.
//! - Post-extraction validation distinguishes antivirus quarantine from network errors.

use crate::external_tools::catalog::{
    inspect_status_at, resolve_spec, ExternalToolId, ExternalToolSpec, ExternalToolState,
    ExternalToolStatus,
};
use crate::external_tools::manifest::{
    build_manifest_for_dir, read_manifest, sha256_file, write_manifest, TOOL_MANIFEST_FILE,
    TOOL_VERSION_FILE,
};
use once_cell::sync::Lazy;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::Emitter;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

pub const EXTERNAL_TOOL_PROGRESS_EVENT: &str = "external-tool-install-progress";

/// Hard upper bound for a single tool archive (128 MiB).
const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);
const PROGRESS_EMIT_BYTES: u64 = 64 * 1024;

static STEAMLESS_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static UCO2_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static LUDUSAVI_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static RCLONE_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

fn tool_lock(id: ExternalToolId) -> &'static Mutex<()> {
    match id {
        ExternalToolId::Steamless => &STEAMLESS_LOCK,
        ExternalToolId::Uco2 => &UCO2_LOCK,
        ExternalToolId::Ludusavi => &LUDUSAVI_LOCK,
        ExternalToolId::Rclone => &RCLONE_LOCK,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalToolInstallProgress {
    pub tool_id: ExternalToolId,
    pub phase: &'static str,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

fn emit_progress(
    app: &tauri::AppHandle,
    tool_id: ExternalToolId,
    phase: &'static str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
) {
    let _ = app.emit(
        EXTERNAL_TOOL_PROGRESS_EVENT,
        ExternalToolInstallProgress {
            tool_id,
            phase,
            downloaded_bytes,
            total_bytes,
        },
    );
}

/// Downloads, verifies, extracts, and atomically installs `tool_id`.
///
/// If another caller already completed the installation while waiting for the
/// per-tool lock, returns the ready status immediately without re-downloading.
pub async fn install_tool(
    app: &tauri::AppHandle,
    tool_id: ExternalToolId,
) -> Result<ExternalToolStatus, String> {
    let _guard = tool_lock(tool_id).lock().await;
    let spec = resolve_spec(tool_id);
    let dest_dir = spec.install_dir();

    let current = inspect_status_at(spec, &dest_dir);
    crate::desk_log_info!(
        "external_tools",
        "sm=ext_tool_install tool={} event=start state={:?} target={}",
        tool_id.as_str(),
        current.state,
        spec.expected_version
    );
    if current.state == ExternalToolState::Ready {
        crate::desk_log_info!(
            "external_tools",
            "sm=ext_tool_install tool={} event=already_ready version={}",
            tool_id.as_str(),
            spec.expected_version
        );
        return Ok(current);
    }

    let parent_dir = dest_dir
        .parent()
        .ok_or_else(|| format!("Invalid install path: {}", dest_dir.display()))?
        .to_path_buf();
    fs::create_dir_all(&parent_dir)
        .map_err(|e| format!("Failed to create {}: {e}", parent_dir.display()))?;
    recover_orphaned_backup(&parent_dir, spec, &dest_dir);
    let after_recovery = inspect_status_at(spec, &dest_dir);
    if after_recovery.state == ExternalToolState::Ready {
        return Ok(after_recovery);
    }
    cleanup_stale_staging(&parent_dir, tool_id);

    let nonce = unique_nonce();
    let staging_dir = parent_dir.join(format!(".tmp-{}-{nonce}", tool_id.as_str()));
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("Failed to create staging directory: {e}"))?;
    let archive_path = staging_dir.join("archive.zip");

    let download_result = download_and_hash(app, spec, &archive_path).await;
    let downloaded_sha = match download_result {
        Ok(sha) => sha,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(error);
        }
    };

    emit_progress(
        app,
        tool_id,
        "verifying",
        spec.download_size_bytes,
        Some(spec.download_size_bytes),
    );
    if !downloaded_sha.eq_ignore_ascii_case(spec.sha256) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(format!(
            "Downloaded {} archive failed SHA-256 verification (expected {}, got {}).",
            spec.display_name, spec.sha256, downloaded_sha
        ));
    }

    emit_progress(
        app,
        tool_id,
        "extracting",
        spec.download_size_bytes,
        Some(spec.download_size_bytes),
    );

    let staging_for_task = staging_dir.clone();
    let dest_for_task = dest_dir.clone();
    let extract_result = tauri::async_runtime::spawn_blocking(move || {
        extract_and_swap_from_zip(&archive_path, &staging_for_task, spec, &dest_for_task)
    })
    .await
    .map_err(|e| format!("External tool install task failed: {e}"))?;

    let _ = fs::remove_dir_all(&staging_dir);

    let status = extract_result?;
    emit_progress(
        app,
        tool_id,
        "finalizing",
        spec.download_size_bytes,
        Some(spec.download_size_bytes),
    );

    crate::desk_log_info!(
        "external_tools",
        "sm=ext_tool_install tool={} event=done version={} dir={}",
        tool_id.as_str(),
        spec.expected_version,
        dest_dir.display()
    );
    Ok(status)
}

/// Removes an installed external tool using its per-tool lock and conservative
/// manifest verification.
pub async fn uninstall_tool(tool_id: ExternalToolId) -> Result<ExternalToolStatus, String> {
    let _guard = tool_lock(tool_id).lock().await;
    let spec = resolve_spec(tool_id);
    let dest_dir = spec.install_dir();

    tauri::async_runtime::spawn_blocking(move || uninstall_tool_at(spec, &dest_dir))
        .await
        .map_err(|e| format!("External tool uninstall task failed: {e}"))?
}

pub(crate) fn uninstall_tool_at(
    spec: &ExternalToolSpec,
    dest_dir: &Path,
) -> Result<ExternalToolStatus, String> {
    crate::desk_log_info!(
        "external_tools",
        "sm=ext_tool_uninstall tool={} event=start dir={}",
        spec.id.as_str(),
        dest_dir.display()
    );

    if let Some(parent_dir) = dest_dir.parent() {
        cleanup_stale_staging(parent_dir, spec.id);
        cleanup_old_backups(parent_dir, spec.id);
    }

    if !path_exists_no_follow(dest_dir)? {
        crate::desk_log_info!(
            "external_tools",
            "sm=ext_tool_uninstall tool={} event=already_missing",
            spec.id.as_str()
        );
        return Ok(inspect_status_at(spec, dest_dir));
    }

    check_no_links(dest_dir)?;

    match read_manifest(dest_dir) {
        Ok(Some(manifest)) => {
            let mut removed_files = 0usize;
            let mut preserved_files = 0usize;
            let mut directories = BTreeSet::new();

            for entry in &manifest.files {
                let path = dest_dir.join(&entry.path);
                for ancestor in path.ancestors().take_while(|p| *p != dest_dir) {
                    check_no_links(ancestor)?;
                }
                if !path_exists_no_follow(&path)? {
                    continue;
                }
                check_no_links(&path)?;
                let actual = sha256_file(&path)?;
                if actual.eq_ignore_ascii_case(&entry.sha256) {
                    remove_file_for_tool(&path, spec.display_name, &entry.path)?;
                    removed_files += 1;
                    for parent in path.ancestors().skip(1).take_while(|p| *p != dest_dir) {
                        directories.insert(parent.to_path_buf());
                    }
                } else {
                    preserved_files += 1;
                }
            }

            let manifest_path = dest_dir.join(TOOL_MANIFEST_FILE);
            if path_exists_no_follow(&manifest_path)? {
                check_no_links(&manifest_path)?;
                remove_file_for_tool(&manifest_path, spec.display_name, TOOL_MANIFEST_FILE)?;
            }

            let mut sorted_dirs: Vec<PathBuf> = directories.into_iter().collect();
            sorted_dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
            sorted_dirs.push(dest_dir.to_path_buf());
            for dir in sorted_dirs {
                check_no_links(&dir)?;
                match fs::remove_dir(&dir) {
                    Ok(()) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                        ) => {}
                    Err(err) => {
                        return Err(format_uninstall_io_error(
                            spec.display_name,
                            &dir.display().to_string(),
                            &err,
                        ));
                    }
                }
            }

            let status = inspect_status_at(spec, dest_dir);
            crate::desk_log_info!(
                "external_tools",
                "sm=ext_tool_uninstall tool={} event=done mode=manifest removed={} preserved={} final_state={:?}",
                spec.id.as_str(),
                removed_files,
                preserved_files,
                status.state
            );
            Ok(status)
        }
        Ok(None) | Err(_) => {
            validate_tree_no_links(dest_dir)?;
            fs::remove_dir_all(dest_dir).map_err(|err| {
                format_uninstall_io_error(spec.display_name, &dest_dir.display().to_string(), &err)
            })?;
            let status = inspect_status_at(spec, dest_dir);
            crate::desk_log_info!(
                "external_tools",
                "sm=ext_tool_uninstall tool={} event=done mode=fallback_dir final_state={:?}",
                spec.id.as_str(),
                status.state
            );
            Ok(status)
        }
    }
}

fn path_exists_no_follow(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("Failed to inspect {}: {err}", path.display())),
    }
}

fn check_no_links(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("Failed to inspect {}: {err}", path.display())),
    };
    if is_link_or_reparse(&meta) {
        return Err(format!(
            "Refusing to modify symbolic link or junction at {}",
            path.display()
        ));
    }
    Ok(())
}

fn validate_tree_no_links(root: &Path) -> Result<(), String> {
    check_no_links(root)?;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries =
            fs::read_dir(&dir).map_err(|err| format!("Failed to read {}: {err}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("Failed to read {}: {err}", dir.display()))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|err| format!("Failed to inspect {}: {err}", path.display()))?;
            if is_link_or_reparse(&meta) {
                return Err(format!(
                    "Refusing to modify symbolic link or junction at {}",
                    path.display()
                ));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn remove_file_for_tool(path: &Path, display_name: &str, rel_label: &str) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format_uninstall_io_error(display_name, rel_label, &err)),
    }
}

fn format_uninstall_io_error(display_name: &str, label: &str, err: &io::Error) -> String {
    let is_in_use = err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5 | 32 | 33));
    if is_in_use {
        crate::desk_log_warn!(
            "external_tools",
            "sm=ext_tool_uninstall tool={} event=file_in_use target={} err={}",
            display_name,
            label,
            err
        );
        format!(
            "Cannot uninstall {display_name}: '{label}' is currently in use. Close any running {display_name} process and try again."
        )
    } else {
        format!("Failed to remove {display_name} file '{label}': {err}")
    }
}

async fn download_and_hash(
    app: &tauri::AppHandle,
    spec: &ExternalToolSpec,
    archive_path: &Path,
) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .user_agent("AetherDesk")
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {e}"))?;

    emit_progress(
        app,
        spec.id,
        "downloading",
        0,
        Some(spec.download_size_bytes),
    );

    let mut response = client.get(spec.download_url).send().await.map_err(|e| {
        crate::desk_log_warn!(
            "external_tools",
            "Download request failed for {}: {}",
            spec.display_name,
            e
        );
        if e.is_timeout() {
            format!(
                "Download timed out for {}. Check your internet connection and try again.",
                spec.display_name
            )
        } else {
            format!(
                "Could not download {}. Check your internet connection and try again.",
                spec.display_name
            )
        }
    })?;

    if !response.status().is_success() {
        crate::desk_log_warn!(
            "external_tools",
            "Download HTTP error for {}: status={}",
            spec.display_name,
            response.status()
        );
        return Err(format!(
            "Could not download {} (HTTP {}). Try again later.",
            spec.display_name,
            response.status().as_u16()
        ));
    }

    let total_bytes = response.content_length().or(Some(spec.download_size_bytes));
    if let Some(len) = total_bytes {
        if len > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "{} archive exceeds maximum allowed size ({} bytes).",
                spec.display_name, len
            ));
        }
    }

    let mut file = tokio::fs::File::create(archive_path)
        .await
        .map_err(|e| format!("Failed to create temporary archive: {e}"))?;
    let mut digest = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();
    let mut last_emitted_bytes: u64 = 0;

    while let Some(chunk) = response.chunk().await.map_err(|e| {
        crate::desk_log_warn!(
            "external_tools",
            "Download stream interrupted for {}: {}",
            spec.display_name,
            e
        );
        format!(
            "Download of {} was interrupted. Check your internet connection and try again.",
            spec.display_name
        )
    })? {
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > MAX_ARCHIVE_BYTES {
            return Err(format!(
                "{} download exceeded maximum allowed size.",
                spec.display_name
            ));
        }
        digest.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Failed to write temporary archive: {e}"))?;

        if downloaded.saturating_sub(last_emitted_bytes) >= PROGRESS_EMIT_BYTES
            || last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL
        {
            emit_progress(app, spec.id, "downloading", downloaded, total_bytes);
            last_emit = Instant::now();
            last_emitted_bytes = downloaded;
        }
    }

    file.flush()
        .await
        .map_err(|e| format!("Failed to flush temporary archive: {e}"))?;
    emit_progress(app, spec.id, "downloading", downloaded, total_bytes);

    Ok(format!("{:x}", digest.finalize()))
}

/// Extracts `archive_path` into `staging_dir`, validates contents, writes
/// `VERSION` and `.aether-manifest.json`, and atomically swaps into `dest_dir`.
pub(crate) fn extract_and_swap_from_zip(
    archive_path: &Path,
    staging_dir: &Path,
    spec: &ExternalToolSpec,
    dest_dir: &Path,
) -> Result<ExternalToolStatus, String> {
    let raw_dir = staging_dir.join("raw");
    extract_zip_safely(archive_path, &raw_dir)?;

    let payload_dir = unwrap_single_root_dir(&raw_dir);
    ensure_version_marker(&payload_dir, spec)?;

    if !spec.is_valid_dir(&payload_dir) {
        return Err(antivirus_quarantine_message(spec.display_name));
    }

    let manifest = build_manifest_for_dir(spec.id.as_str(), spec.expected_version, &payload_dir)?;
    write_manifest(&payload_dir, &manifest)?;

    swap_directory_atomic(&payload_dir, dest_dir, spec.id)?;

    let status = inspect_status_at(spec, dest_dir);
    if status.state != ExternalToolState::Ready {
        return Err(antivirus_quarantine_message(spec.display_name));
    }
    Ok(status)
}

fn antivirus_quarantine_message(display_name: &str) -> String {
    format!(
        "{display_name} archive passed checksum verification, but required files are missing after extraction. Your antivirus may have quarantined files in ExternalTools — add an exclusion for the AetherDesk folder and try again."
    )
}

fn extract_zip_safely(archive_path: &Path, target_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(target_dir)
        .map_err(|e| format!("Failed to create extraction directory: {e}"))?;
    let file = fs::File::open(archive_path)
        .map_err(|e| format!("Failed to open downloaded archive: {e}"))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Downloaded file is not a valid ZIP archive: {e}"))?;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("Failed to read ZIP entry #{idx}: {e}"))?;
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(format!(
                "ZIP archive contains an unsafe path: {:?}",
                entry.name()
            ));
        };
        if entry.is_symlink() {
            return Err(format!(
                "ZIP archive contains an unsupported symlink: {:?}",
                entry.name()
            ));
        }

        let out_path = target_dir.join(&rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Failed to create {}: {e}", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
            }
            let mut out_file = fs::File::create(&out_path)
                .map_err(|e| format!("Failed to extract {}: {e}", out_path.display()))?;
            io::copy(&mut entry, &mut out_file)
                .map_err(|e| format!("Failed to write {}: {e}", out_path.display()))?;
            out_file
                .flush()
                .map_err(|e| format!("Failed to flush {}: {e}", out_path.display()))?;
        }
    }

    Ok(())
}

/// If `dir` contains a single subdirectory and no files, returns that child
/// directory so archives packaged with or without a top-level wrapper folder
/// both work identically.
fn unwrap_single_root_dir(dir: &Path) -> PathBuf {
    let Ok(entries) = fs::read_dir(dir) else {
        return dir.to_path_buf();
    };
    let mut subdirs = Vec::new();
    let mut file_count = 0usize;
    for entry in entries.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            subdirs.push(entry.path());
        } else {
            file_count += 1;
        }
    }
    if file_count == 0 && subdirs.len() == 1 {
        subdirs
            .into_iter()
            .next()
            .unwrap_or_else(|| dir.to_path_buf())
    } else {
        dir.to_path_buf()
    }
}

/// Ensures `VERSION` exists in `payload_dir` and matches `spec.expected_version`.
///
/// Tools that do not ship a `VERSION` file (Steamless) receive one here; tools
/// that already ship one (UCOnline2) are verified against `expected_version`.
fn ensure_version_marker(payload_dir: &Path, spec: &ExternalToolSpec) -> Result<(), String> {
    let version_path = payload_dir.join(TOOL_VERSION_FILE);
    if version_path.is_file() {
        let actual = fs::read_to_string(&version_path)
            .map_err(|e| format!("Failed to read {}: {e}", version_path.display()))?;
        let trimmed = actual.trim();
        if trimmed != spec.expected_version {
            return Err(format!(
                "{} archive version mismatch: expected {}, archive contains '{}'.",
                spec.display_name, spec.expected_version, trimmed
            ));
        }
    } else {
        fs::write(&version_path, format!("{}\n", spec.expected_version))
            .map_err(|e| format!("Failed to write {}: {e}", version_path.display()))?;
    }
    Ok(())
}

/// Atomically replaces `dest_dir` with `payload_dir`, rolling back on failure.
fn swap_directory_atomic(
    payload_dir: &Path,
    dest_dir: &Path,
    tool_id: ExternalToolId,
) -> Result<(), String> {
    let parent = dest_dir
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", dest_dir.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;

    let backup_dir = if dest_dir.exists() {
        let bak = parent.join(format!(".bak-{}-{}", tool_id.as_str(), unique_nonce()));
        fs::rename(dest_dir, &bak).map_err(|e| {
            if e.kind() == io::ErrorKind::PermissionDenied {
                "Cannot replace existing tool files because one or more files are currently in use. Close any running instances and try again.".to_string()
            } else {
                format!("Failed to stage previous tool directory for replacement: {e}")
            }
        })?;
        Some(bak)
    } else {
        None
    };

    if let Err(err) = fs::rename(payload_dir, dest_dir) {
        if let Some(bak) = &backup_dir {
            let _ = fs::rename(bak, dest_dir);
        }
        return Err(format!(
            "Failed to finalize installation into {}: {err}",
            dest_dir.display()
        ));
    }

    if let Some(bak) = backup_dir {
        let _ = fs::remove_dir_all(bak);
    }
    cleanup_old_backups(parent, tool_id);

    Ok(())
}

/// Restores a valid `.bak-<tool>-*` directory back to `dest_dir` if a previous
/// swap crashed between moving the old install aside and moving the new one in.
pub(crate) fn recover_orphaned_backup(
    parent_dir: &Path,
    spec: &ExternalToolSpec,
    dest_dir: &Path,
) -> bool {
    if dest_dir.exists() {
        return false;
    }
    let bak_prefix = format!(".bak-{}-", spec.id.as_str());
    let Ok(entries) = fs::read_dir(parent_dir) else {
        return false;
    };
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            name.starts_with(&bak_prefix).then(|| entry.path())
        })
        .collect();
    candidates.sort();
    for candidate in candidates.into_iter().rev() {
        if spec.is_valid_dir(&candidate) && fs::rename(&candidate, dest_dir).is_ok() {
            crate::desk_log_warn!(
                "external_tools",
                "sm=ext_tool_install tool={} event=recovered_orphaned_backup from={}",
                spec.id.as_str(),
                candidate.display()
            );
            return true;
        }
    }
    false
}

/// Best-effort cleanup of orphaned `.tmp-<tool>-*` staging directories only.
/// Preserves `.bak-<tool>-*` backups until a new Ready install is swapped in.
pub(crate) fn cleanup_stale_staging(parent_dir: &Path, tool_id: ExternalToolId) {
    let tmp_prefix = format!(".tmp-{}-", tool_id.as_str());
    let Ok(entries) = fs::read_dir(parent_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with(&tmp_prefix) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Removes leftover `.bak-<tool>-*` directories after a new Ready install has
/// been committed in place.
fn cleanup_old_backups(parent_dir: &Path, tool_id: ExternalToolId) {
    let bak_prefix = format!(".bak-{}-", tool_id.as_str());
    let Ok(entries) = fs::read_dir(parent_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with(&bak_prefix) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn unique_nonce() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_tools::manifest::read_manifest;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for (name, bytes) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    fn fake_spec(version: &'static str, validator: fn(&Path) -> bool) -> ExternalToolSpec {
        ExternalToolSpec {
            id: ExternalToolId::Uco2,
            display_name: "UCOnline2",
            expected_version: version,
            download_url: "https://example.invalid/tool.zip",
            sha256: "0000",
            download_size_bytes: 100,
            install_dir_fn: || PathBuf::from("unused"),
            validator,
        }
    }

    fn valid_uco2(dir: &Path) -> bool {
        dir.join("x64/steam_api64.dll").is_file()
            && dir.join("x86/steam_api.dll").is_file()
            && dir.join("plugins/test.dll").is_file()
    }

    #[test]
    fn extracts_flat_zip_and_writes_manifest() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("uco2.zip");
        write_zip(
            &zip_path,
            &[
                ("VERSION", b"v1.19.8\n"),
                ("x64/steam_api64.dll", b"x64"),
                ("x86/steam_api.dll", b"x86"),
                ("plugins/test.dll", b"plug"),
            ],
        );

        let staging = tmp.path().join(".tmp-uco2");
        fs::create_dir_all(&staging).unwrap();
        let dest = tmp.path().join("UCOnline2");
        let spec = fake_spec("v1.19.8", valid_uco2);

        let status = extract_and_swap_from_zip(&zip_path, &staging, &spec, &dest).unwrap();
        assert_eq!(status.state, ExternalToolState::Ready);
        assert_eq!(status.installed_version.as_deref(), Some("v1.19.8"));

        let manifest = read_manifest(&dest).unwrap().expect("manifest written");
        assert_eq!(manifest.version, "v1.19.8");
        assert_eq!(manifest.files.len(), 4);
    }

    #[test]
    fn unwraps_single_top_level_wrapper_directory() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("wrapped.zip");
        write_zip(
            &zip_path,
            &[
                ("UCO2-v1.19.8/VERSION", b"v1.19.8"),
                ("UCO2-v1.19.8/x64/steam_api64.dll", b"x64"),
                ("UCO2-v1.19.8/x86/steam_api.dll", b"x86"),
                ("UCO2-v1.19.8/plugins/test.dll", b"plug"),
            ],
        );

        let staging = tmp.path().join(".tmp-uco2");
        fs::create_dir_all(&staging).unwrap();
        let dest = tmp.path().join("UCOnline2");
        let spec = fake_spec("v1.19.8", valid_uco2);

        let status = extract_and_swap_from_zip(&zip_path, &staging, &spec, &dest).unwrap();
        assert_eq!(status.state, ExternalToolState::Ready);
        assert!(dest.join("x64/steam_api64.dll").is_file());
    }

    #[test]
    fn rejects_zip_slip_entries() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("evil.zip");
        write_zip(&zip_path, &[("../escape.txt", b"nope")]);

        let staging = tmp.path().join(".tmp-uco2");
        fs::create_dir_all(&staging).unwrap();
        let dest = tmp.path().join("UCOnline2");
        let spec = fake_spec("v1.19.8", valid_uco2);

        let err = extract_and_swap_from_zip(&zip_path, &staging, &spec, &dest).unwrap_err();
        assert!(err.contains("unsafe path"));
        assert!(!tmp.path().join("escape.txt").exists());
    }

    #[test]
    fn replaces_outdated_install_atomically() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("UCOnline2");
        fs::create_dir_all(dest.join("x64")).unwrap();
        fs::write(dest.join("VERSION"), "v1.18.0").unwrap();
        fs::write(dest.join("old_leftover.dll"), b"stale").unwrap();

        let zip_path = tmp.path().join("new.zip");
        write_zip(
            &zip_path,
            &[
                ("VERSION", b"v1.19.8"),
                ("x64/steam_api64.dll", b"new-x64"),
                ("x86/steam_api.dll", b"new-x86"),
                ("plugins/test.dll", b"new-plug"),
            ],
        );

        let staging = tmp.path().join(".tmp-uco2");
        fs::create_dir_all(&staging).unwrap();
        let spec = fake_spec("v1.19.8", valid_uco2);

        let status = extract_and_swap_from_zip(&zip_path, &staging, &spec, &dest).unwrap();
        assert_eq!(status.state, ExternalToolState::Ready);
        assert!(!dest.join("old_leftover.dll").exists());
        assert_eq!(
            fs::read(dest.join("x64/steam_api64.dll")).unwrap(),
            b"new-x64"
        );
    }

    #[test]
    fn rejects_archive_with_wrong_version_marker() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("wrong.zip");
        write_zip(
            &zip_path,
            &[
                ("VERSION", b"v1.18.0"),
                ("x64/steam_api64.dll", b"x64"),
                ("x86/steam_api.dll", b"x86"),
                ("plugins/test.dll", b"plug"),
            ],
        );

        let staging = tmp.path().join(".tmp-uco2");
        fs::create_dir_all(&staging).unwrap();
        let dest = tmp.path().join("UCOnline2");
        let spec = fake_spec("v1.19.8", valid_uco2);

        let err = extract_and_swap_from_zip(&zip_path, &staging, &spec, &dest).unwrap_err();
        assert!(err.contains("version mismatch"));
        assert!(!dest.exists());
    }

    #[test]
    fn cleanup_stale_staging_preserves_bak_directories_until_new_install_succeeds() {
        let tmp = TempDir::new().unwrap();
        let stale_tmp = tmp.path().join(".tmp-steamless-123");
        let preserved_bak = tmp.path().join(".bak-steamless-456");
        fs::create_dir_all(&stale_tmp).unwrap();
        fs::create_dir_all(&preserved_bak).unwrap();
        fs::write(preserved_bak.join("Steamless.CLI.exe"), b"good-backup").unwrap();

        cleanup_stale_staging(tmp.path(), ExternalToolId::Steamless);

        assert!(
            !stale_tmp.exists(),
            "stale .tmp-* staging should be removed"
        );
        assert!(
            preserved_bak.exists(),
            "orphaned .bak-* must NOT be deleted before a new Ready tool exists"
        );
    }

    #[test]
    fn uninstall_tool_at_removes_manifest_verified_install_and_stale_dirs() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("uco2.zip");
        write_zip(
            &zip_path,
            &[
                ("VERSION", b"v1.19.8"),
                ("x64/steam_api64.dll", b"x64"),
                ("x86/steam_api.dll", b"x86"),
                ("plugins/test.dll", b"plug"),
            ],
        );

        let staging = tmp.path().join(".tmp-uco2-install");
        fs::create_dir_all(&staging).unwrap();
        let dest = tmp.path().join("UCOnline2");
        let spec = fake_spec("v1.19.8", valid_uco2);
        extract_and_swap_from_zip(&zip_path, &staging, &spec, &dest).unwrap();

        let stale_tmp = tmp.path().join(".tmp-uco2-old");
        let stale_bak = tmp.path().join(".bak-uco2-old");
        fs::create_dir_all(&stale_tmp).unwrap();
        fs::create_dir_all(&stale_bak).unwrap();

        let status = uninstall_tool_at(&spec, &dest).unwrap();
        assert_eq!(status.state, ExternalToolState::Missing);
        assert!(!dest.exists(), "empty tool directory should be removed");
        assert!(!stale_tmp.exists(), "stale .tmp-* should be cleaned");
        assert!(!stale_bak.exists(), "stale .bak-* should be cleaned");
    }

    #[test]
    fn uninstall_tool_at_preserves_user_modified_and_extra_files() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("uco2.zip");
        write_zip(
            &zip_path,
            &[
                ("VERSION", b"v1.19.8"),
                ("x64/steam_api64.dll", b"x64"),
                ("x86/steam_api.dll", b"x86"),
                ("plugins/test.dll", b"plug"),
            ],
        );

        let staging = tmp.path().join(".tmp-uco2-install");
        fs::create_dir_all(&staging).unwrap();
        let dest = tmp.path().join("UCOnline2");
        let spec = fake_spec("v1.19.8", valid_uco2);
        extract_and_swap_from_zip(&zip_path, &staging, &spec, &dest).unwrap();

        // User modifies a tracked file and adds an extra custom file.
        fs::write(dest.join("plugins/test.dll"), b"user-modified").unwrap();
        fs::write(dest.join("user-notes.txt"), b"keep-me").unwrap();

        let status = uninstall_tool_at(&spec, &dest).unwrap();
        assert_ne!(status.state, ExternalToolState::Ready);
        assert!(!dest.join("x64/steam_api64.dll").exists());
        assert!(!dest.join("x86/steam_api.dll").exists());
        assert!(!dest.join(".aether-manifest.json").exists());
        assert_eq!(
            fs::read(dest.join("plugins/test.dll")).unwrap(),
            b"user-modified"
        );
        assert_eq!(fs::read(dest.join("user-notes.txt")).unwrap(), b"keep-me");
    }

    #[test]
    fn uninstall_tool_at_falls_back_cleanly_when_manifest_is_missing() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("UCOnline2");
        fs::create_dir_all(dest.join("x64")).unwrap();
        fs::write(dest.join("x64/steam_api64.dll"), b"partial").unwrap();
        let spec = fake_spec("v1.19.8", valid_uco2);

        let status = uninstall_tool_at(&spec, &dest).unwrap();
        assert_eq!(status.state, ExternalToolState::Missing);
        assert!(!dest.exists());
    }

    #[test]
    fn uninstall_tool_at_is_noop_when_already_missing() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("UCOnline2");
        let spec = fake_spec("v1.19.8", valid_uco2);

        let status = uninstall_tool_at(&spec, &dest).unwrap();
        assert_eq!(status.state, ExternalToolState::Missing);
    }
}
