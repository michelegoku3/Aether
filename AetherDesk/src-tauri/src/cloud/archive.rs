//! Deterministic ZIP packaging and extraction for unified Local-First save backups.
//!
//! Per-game save archives live under `<AetherData>/backup/<app_id>/saves/`:
//! - `latest.zip` — compressed snapshot of the game's Ludusavi staging tree
//! - `meta.json` — origin metadata, content SHA-256, file count, and byte totals
//! - `safety/<snapshot_id>.zip` — pre-restore safety snapshots

use crate::cloud::rclone::RcloneAdapter;
use crate::cloud::runner::ProcessRunner;
use crate::cloud::types::{CloudError, SaveMachineMeta};
use crate::core::state_io::write_atomic;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

/// Canonical filename for a game's latest local save archive.
pub const LOCAL_SAVES_ARCHIVE_NAME: &str = "latest.zip";
/// Canonical filename for a game's latest local save metadata sidecar.
pub const LOCAL_SAVES_META_NAME: &str = "meta.json";
/// Canonical filename for the unified remote index stored at `<remote_base>/index.json`.
pub const REMOTE_INDEX_NAME: &str = "index.json";

fn default_index_version() -> u32 {
    1
}

/// Unified remote metadata index mapping Steam AppIDs to their latest cloud save metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCloudIndex {
    #[serde(default = "default_index_version")]
    pub version: u32,
    #[serde(default)]
    pub apps: BTreeMap<u32, SaveMachineMeta>,
}

impl Default for RemoteCloudIndex {
    fn default() -> Self {
        Self {
            version: default_index_version(),
            apps: BTreeMap::new(),
        }
    }
}

/// Allocates a per-call temporary filename inside `staging_dir` so concurrent
/// index fetches or uploads within the same process never collide on one path.
fn unique_index_temp_path(staging_dir: &Path, prefix: &str) -> PathBuf {
    static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    staging_dir.join(format!("{prefix}_{}_{seq}.json", std::process::id()))
}

/// Fetches `<remote_base>/index.json` in a single `rclone copyto` call.
///
/// Fails closed on network errors, unreadable payloads, corrupt JSON, or
/// unsupported index schema versions so callers never mistake a transient error
/// or corrupted remote index for an empty cloud and overwrite existing entries.
pub fn fetch_remote_index<R: ProcessRunner>(
    rclone: &RcloneAdapter<R>,
    remote_base: &str,
    staging_dir: &Path,
) -> Result<RemoteCloudIndex, CloudError> {
    fs::create_dir_all(staging_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_dir.display())))?;
    let temp_path = unique_index_temp_path(staging_dir, "remote_index");
    let _ = fs::remove_file(&temp_path);
    let remote_spec = format!("{remote_base}/{REMOTE_INDEX_NAME}");
    let copied = rclone.copy_file_optional(&remote_spec, &temp_path.to_string_lossy())?;
    if !copied {
        let _ = fs::remove_file(&temp_path);
        crate::desk_log_info!(
            "cloud",
            "sm=cloud_index event=fetch state=absent action=init_empty"
        );
        return Ok(RemoteCloudIndex::default());
    }
    let read_res = fs::read(&temp_path);
    let _ = fs::remove_file(&temp_path);
    let bytes = read_res.map_err(|e| {
        crate::desk_log_error!(
            "cloud",
            "sm=cloud_index event=fetch state=read_error err={e}"
        );
        CloudError::Io(format!("read remote index temp file: {e}"))
    })?;
    let parsed: RemoteCloudIndex = serde_json::from_slice(&bytes).map_err(|e| {
        crate::desk_log_error!(
            "cloud",
            "sm=cloud_index event=fetch state=corrupt_refused err={e}"
        );
        CloudError::InvalidData(format!(
            "Remote cloud index.json is corrupt; refusing overwrite: {e}"
        ))
    })?;
    if parsed.version == 0 || parsed.version > 1 {
        crate::desk_log_error!(
            "cloud",
            "sm=cloud_index event=fetch state=unsupported_version version={}",
            parsed.version
        );
        return Err(CloudError::InvalidData(format!(
            "Unsupported remote cloud index version {}; refusing overwrite",
            parsed.version
        )));
    }
    crate::desk_log_debug!(
        "cloud",
        "sm=cloud_index event=fetch state=present version={} apps={}",
        parsed.version,
        parsed.apps.len()
    );
    Ok(parsed)
}

/// Uploads the full `RemoteCloudIndex` to `<remote_base>/index.json`.
pub fn upload_remote_index<R: ProcessRunner>(
    rclone: &RcloneAdapter<R>,
    remote_base: &str,
    staging_dir: &Path,
    index: &RemoteCloudIndex,
) -> Result<(), CloudError> {
    fs::create_dir_all(staging_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_dir.display())))?;
    let temp_path = unique_index_temp_path(staging_dir, "upload_index");
    let bytes = serde_json::to_vec_pretty(index)
        .map_err(|e| CloudError::InvalidData(format!("serialize remote index: {e}")))?;
    write_atomic(&temp_path, &bytes)
        .map_err(|e| CloudError::Io(format!("write remote index temp file: {e}")))?;
    let remote_spec = format!("{remote_base}/{REMOTE_INDEX_NAME}");
    let res = rclone.copy_file(&temp_path.to_string_lossy(), &remote_spec);
    let _ = fs::remove_file(&temp_path);
    match &res {
        Ok(()) => crate::desk_log_info!(
            "cloud",
            "sm=cloud_index event=upload state=committed apps={}",
            index.apps.len()
        ),
        Err(e) => {
            crate::desk_log_warn!("cloud", "sm=cloud_index event=upload state=failed err={e}");
        }
    }
    res
}

/// Commits one game's metadata into a shared in-memory `RemoteCloudIndex` and
/// uploads `<remote_base>/index.json` immediately. If the upload fails, the
/// in-memory entry is rolled back so subsequent batch items and local
/// checkpoints stay consistent with the remote state.
pub fn commit_shared_remote_index_entry<R: ProcessRunner>(
    rclone: &RcloneAdapter<R>,
    remote_base: &str,
    staging_dir: &Path,
    shared_index: &mut RemoteCloudIndex,
    meta: SaveMachineMeta,
) -> Result<(), CloudError> {
    let app_id = meta.app_id;
    let previous = shared_index.apps.insert(app_id, meta);
    if let Err(err) = upload_remote_index(rclone, remote_base, staging_dir, shared_index) {
        match previous {
            Some(prev) => {
                shared_index.apps.insert(app_id, prev);
            }
            None => {
                shared_index.apps.remove(&app_id);
            }
        }
        crate::desk_log_warn!(
            "cloud",
            "sm=cloud_index event=batch_commit_rollback app_id={app_id} err={err}"
        );
        return Err(err);
    }
    Ok(())
}

/// Performs a read-merge-write upsert of a single game's metadata into
/// `<remote_base>/index.json` so concurrent entries for other games are preserved.
pub fn upsert_remote_index_entry<R: ProcessRunner>(
    rclone: &RcloneAdapter<R>,
    remote_base: &str,
    staging_dir: &Path,
    meta: SaveMachineMeta,
) -> Result<(), CloudError> {
    let mut index = fetch_remote_index(rclone, remote_base, staging_dir)?;
    index.apps.insert(meta.app_id, meta);
    upload_remote_index(rclone, remote_base, staging_dir, &index)
}

/// Removes a single game's metadata entry from `<remote_base>/index.json` if present.
pub fn remove_remote_index_entry<R: ProcessRunner>(
    rclone: &RcloneAdapter<R>,
    remote_base: &str,
    staging_dir: &Path,
    app_id: u32,
) -> Result<(), CloudError> {
    let mut index = fetch_remote_index(rclone, remote_base, staging_dir)?;
    if index.apps.remove(&app_id).is_some() {
        upload_remote_index(rclone, remote_base, staging_dir, &index)?;
    }
    Ok(())
}

/// Summary of a packed directory's logical contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivePackSummary {
    pub content_sha256: String,
    pub file_count: u64,
    pub uncompressed_bytes: u64,
    pub archive_bytes: u64,
}

/// Summary of an existing local save backup under `<AetherData>/backup/<app_id>/saves/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSaveBackupInfo {
    pub archive_bytes: u64,
    pub updated_at: u64,
    pub meta: SaveMachineMeta,
}

fn collect_sorted_files(
    base: &Path,
    current: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), CloudError> {
    if !current.is_dir() {
        return Ok(());
    }
    let entries = fs::read_dir(current)
        .map_err(|e| CloudError::Io(format!("read_dir {}: {e}", current.display())))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_sorted_files(base, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(base)
                .map_err(|e| CloudError::Io(format!("strip_prefix {}: {e}", path.display())))?;
            let rel_posix = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel_posix, path));
        }
    }
    Ok(())
}

fn deterministic_zip_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::default())
}

fn temp_zip_path(dst_zip: &Path) -> PathBuf {
    let mut name = dst_zip.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    dst_zip.with_file_name(name)
}

fn finalize_temp_zip(tmp_path: &Path, dst_zip: &Path) -> Result<u64, CloudError> {
    if dst_zip.exists() {
        let _ = fs::remove_file(dst_zip);
    }
    fs::rename(tmp_path, dst_zip).map_err(|e| {
        let _ = fs::remove_file(tmp_path);
        CloudError::Io(format!(
            "rename {} -> {}: {e}",
            tmp_path.display(),
            dst_zip.display()
        ))
    })?;
    let archive_bytes = fs::metadata(dst_zip).map(|m| m.len()).unwrap_or(0);
    Ok(archive_bytes)
}

/// Packs all files under `src_dir` into `dst_zip` deterministically (sorted
/// relative POSIX paths, Deflate compression, fixed entry timestamps) and
/// computes the logical SHA-256 over sorted relative paths and raw file bytes.
pub fn pack_dir_to_zip(src_dir: &Path, dst_zip: &Path) -> Result<ArchivePackSummary, CloudError> {
    if let Some(parent) = dst_zip.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", parent.display())))?;
    }

    let mut files = Vec::new();
    collect_sorted_files(src_dir, src_dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let tmp_path = temp_zip_path(dst_zip);
    let file = File::create(&tmp_path)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", tmp_path.display())))?;
    let mut zip = ZipWriter::new(file);
    let opts = deterministic_zip_options();

    let mut hasher = Sha256::new();
    let mut file_count = 0u64;
    let mut uncompressed_bytes = 0u64;
    let mut buf = [0u8; 64 * 1024];

    for (rel_posix, abs_path) in &files {
        hasher.update(rel_posix.as_bytes());
        hasher.update([0u8]);

        zip.start_file(rel_posix, opts)
            .map_err(|e| CloudError::Io(format!("zip start_file {rel_posix}: {e}")))?;

        let mut reader = File::open(abs_path)
            .map_err(|e| CloudError::Io(format!("open {}: {e}", abs_path.display())))?;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| CloudError::Io(format!("read {}: {e}", abs_path.display())))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            zip.write_all(&buf[..n])
                .map_err(|e| CloudError::Io(format!("zip write {rel_posix}: {e}")))?;
            uncompressed_bytes = uncompressed_bytes.saturating_add(n as u64);
        }
        hasher.update([0xFFu8]);
        file_count = file_count.saturating_add(1);
    }

    zip.finish()
        .map_err(|e| CloudError::Io(format!("zip finish {}: {e}", tmp_path.display())))?;

    let archive_bytes = finalize_temp_zip(&tmp_path, dst_zip)?;
    let content_sha256 = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();

    Ok(ArchivePackSummary {
        content_sha256,
        file_count,
        uncompressed_bytes,
        archive_bytes,
    })
}

/// Packs multiple named source directories and/or extra raw byte entries into
/// a single ZIP archive at `dst_zip`, returning the final archive size in bytes.
pub fn write_zip_from_sources(
    dst_zip: &Path,
    dir_sources: &[(&str, &Path)],
    raw_entries: &[(&str, &[u8])],
) -> Result<u64, CloudError> {
    if let Some(parent) = dst_zip.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", parent.display())))?;
    }

    let tmp_path = temp_zip_path(dst_zip);
    let file = File::create(&tmp_path)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", tmp_path.display())))?;
    let mut zip = ZipWriter::new(file);
    let opts = deterministic_zip_options();

    for (prefix, src_path) in dir_sources {
        let prefix_clean = prefix.trim_matches('/');
        if src_path.is_file() {
            let file_name = src_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            let entry_name = if prefix_clean.is_empty() {
                file_name.to_string()
            } else {
                format!("{prefix_clean}/{file_name}")
            };
            zip.start_file(&entry_name, opts)
                .map_err(|e| CloudError::Io(format!("zip start_file {entry_name}: {e}")))?;
            let mut reader = File::open(src_path)
                .map_err(|e| CloudError::Io(format!("open {}: {e}", src_path.display())))?;
            io::copy(&mut reader, &mut zip)
                .map_err(|e| CloudError::Io(format!("zip copy {entry_name}: {e}")))?;
        } else if src_path.is_dir() {
            let mut files = Vec::new();
            collect_sorted_files(src_path, src_path, &mut files)?;
            files.sort_by(|a, b| a.0.cmp(&b.0));
            for (rel_posix, abs_path) in &files {
                let entry_name = if prefix_clean.is_empty() {
                    rel_posix.clone()
                } else {
                    format!("{prefix_clean}/{rel_posix}")
                };
                zip.start_file(&entry_name, opts)
                    .map_err(|e| CloudError::Io(format!("zip start_file {entry_name}: {e}")))?;
                let mut reader = File::open(abs_path)
                    .map_err(|e| CloudError::Io(format!("open {}: {e}", abs_path.display())))?;
                io::copy(&mut reader, &mut zip)
                    .map_err(|e| CloudError::Io(format!("zip copy {entry_name}: {e}")))?;
            }
        }
    }

    for (entry_name, bytes) in raw_entries {
        let clean = entry_name.trim_matches('/');
        zip.start_file(clean, opts)
            .map_err(|e| CloudError::Io(format!("zip start_file {clean}: {e}")))?;
        zip.write_all(bytes)
            .map_err(|e| CloudError::Io(format!("zip write {clean}: {e}")))?;
    }

    zip.finish()
        .map_err(|e| CloudError::Io(format!("zip finish {}: {e}", tmp_path.display())))?;

    finalize_temp_zip(&tmp_path, dst_zip)
}

/// Safely extracts `src_zip` into `dst_dir` (rejecting path traversal / zip-slip),
/// returning the sorted list of top-level directory names present in the archive.
pub fn unpack_zip_to_dir(src_zip: &Path, dst_dir: &Path) -> Result<Vec<String>, CloudError> {
    let file = File::open(src_zip)
        .map_err(|e| CloudError::Io(format!("open {}: {e}", src_zip.display())))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| CloudError::InvalidData(format!("open zip {}: {e}", src_zip.display())))?;

    fs::create_dir_all(dst_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", dst_dir.display())))?;

    let mut top_dirs = BTreeSet::new();

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| CloudError::InvalidData(format!("read zip entry #{i}: {e}")))?;
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(CloudError::InvalidData(format!(
                "Unsafe zip entry path in {}: {:?}",
                src_zip.display(),
                entry.name()
            )));
        };

        let mut comps = rel_path.components();
        if let Some(first) = comps.next() {
            if comps.next().is_some() || entry.is_dir() {
                top_dirs.insert(first.as_os_str().to_string_lossy().into_owned());
            }
        }

        let out_path = dst_dir.join(&rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| CloudError::Io(format!("create {}: {e}", out_path.display())))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| CloudError::Io(format!("create {}: {e}", parent.display())))?;
            }
            let mut out_file = File::create(&out_path)
                .map_err(|e| CloudError::Io(format!("create {}: {e}", out_path.display())))?;
            io::copy(&mut entry, &mut out_file)
                .map_err(|e| CloudError::Io(format!("extract {}: {e}", out_path.display())))?;
        }
    }

    Ok(top_dirs.into_iter().collect())
}

/// Reads a single named file from inside a ZIP archive, returning `None` if missing.
pub fn read_zip_entry_bytes(
    src_zip: &Path,
    entry_name: &str,
) -> Result<Option<Vec<u8>>, CloudError> {
    let file = File::open(src_zip)
        .map_err(|e| CloudError::Io(format!("open {}: {e}", src_zip.display())))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| CloudError::InvalidData(format!("open zip {}: {e}", src_zip.display())))?;

    let result = match archive.by_name(entry_name) {
        Ok(mut entry) => {
            let mut out = Vec::new();
            entry
                .read_to_end(&mut out)
                .map_err(|e| CloudError::Io(format!("read zip entry {entry_name}: {e}")))?;
            Ok(Some(out))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(CloudError::InvalidData(format!(
            "read zip entry {entry_name}: {e}"
        ))),
    };
    result
}

/// Writes `<saves_dir>/latest.zip` and `<saves_dir>/meta.json` atomically from
/// `staging_dir`, returning the archive summary.
pub fn write_local_save_backup(
    saves_dir: &Path,
    staging_dir: &Path,
    meta: &SaveMachineMeta,
) -> Result<ArchivePackSummary, CloudError> {
    fs::create_dir_all(saves_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", saves_dir.display())))?;
    let archive_path = saves_dir.join(LOCAL_SAVES_ARCHIVE_NAME);
    let summary = pack_dir_to_zip(staging_dir, &archive_path)?;
    let meta_bytes = serde_json::to_vec_pretty(meta)
        .map_err(|e| CloudError::InvalidData(format!("serialize local save meta: {e}")))?;
    write_atomic(&saves_dir.join(LOCAL_SAVES_META_NAME), &meta_bytes)
        .map_err(|e| CloudError::Io(format!("write local save meta.json: {e}")))?;
    Ok(summary)
}

/// Reads local save backup metadata and archive size for `app_id` if present
/// under `<backup_root>/<app_id>/saves/`.
pub fn read_local_save_info(backup_root: &Path, app_id: u32) -> Option<LocalSaveBackupInfo> {
    let saves_dir = backup_root.join(app_id.to_string()).join("saves");
    let archive_path = saves_dir.join(LOCAL_SAVES_ARCHIVE_NAME);
    let archive_bytes = fs::metadata(&archive_path).ok()?.len();
    let meta_bytes = fs::read(saves_dir.join(LOCAL_SAVES_META_NAME)).ok()?;
    let meta: SaveMachineMeta = serde_json::from_slice(&meta_bytes).ok()?;
    Some(LocalSaveBackupInfo {
        archive_bytes,
        updated_at: meta.updated_at,
        meta,
    })
}

/// Result returned by full backup folder export/import operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupArchiveReport {
    pub path: String,
    pub file_count: u64,
    pub archive_bytes: u64,
}

fn is_valid_backup_archive_rel_path(rel_path: &Path) -> bool {
    let mut comps = rel_path.components();
    let Some(first) = comps.next() else {
        return false;
    };
    let first_str = first.as_os_str().to_string_lossy();
    if first_str.eq_ignore_ascii_case("playtime") {
        return comps.next().is_some();
    }
    if first_str.chars().all(|c| c.is_ascii_digit()) && !first_str.is_empty() {
        let Some(second) = comps.next() else {
            return false;
        };
        let second_str = second.as_os_str().to_string_lossy();
        return matches!(
            second_str.to_ascii_lowercase().as_str(),
            "lua" | "achievements" | "saves" | "original" | "crack"
        );
    }
    false
}

/// Exports the entire `<AetherData>/backup` directory into a single `.zip`
/// archive at `dst_zip`, skipping transient `.tmp` / `.dl` files.
pub fn export_backup_root_to_zip(
    backup_root: &Path,
    dst_zip: &Path,
) -> Result<BackupArchiveReport, CloudError> {
    if let Some(parent) = dst_zip.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", parent.display())))?;
    }
    let mut files = Vec::new();
    collect_sorted_files(backup_root, backup_root, &mut files)?;
    files.retain(|(rel, _)| !rel.ends_with(".tmp") && !rel.ends_with(".dl"));
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let tmp_path = temp_zip_path(dst_zip);
    let file = File::create(&tmp_path)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", tmp_path.display())))?;
    let mut zip = ZipWriter::new(file);
    let opts = deterministic_zip_options();

    let mut file_count = 0u64;
    for (rel_posix, abs_path) in &files {
        zip.start_file(rel_posix, opts)
            .map_err(|e| CloudError::Io(format!("zip start_file {rel_posix}: {e}")))?;
        let mut reader = File::open(abs_path)
            .map_err(|e| CloudError::Io(format!("open {}: {e}", abs_path.display())))?;
        io::copy(&mut reader, &mut zip)
            .map_err(|e| CloudError::Io(format!("zip copy {rel_posix}: {e}")))?;
        file_count = file_count.saturating_add(1);
    }
    zip.finish()
        .map_err(|e| CloudError::Io(format!("zip finish {}: {e}", tmp_path.display())))?;
    let archive_bytes = finalize_temp_zip(&tmp_path, dst_zip)?;

    Ok(BackupArchiveReport {
        path: dst_zip.to_string_lossy().into_owned(),
        file_count,
        archive_bytes,
    })
}

/// Safely imports a previously exported backup `.zip` into `backup_root`,
/// rejecting zip-slip or unrecognized top-level paths and preserving any
/// existing `<app_id>/saves/latest.zip` inside `saves/safety/` before overwrite.
pub fn import_backup_archive_into_root(
    src_zip: &Path,
    backup_root: &Path,
    safety_retention: usize,
) -> Result<BackupArchiveReport, CloudError> {
    let file = File::open(src_zip)
        .map_err(|e| CloudError::Io(format!("open {}: {e}", src_zip.display())))?;
    let archive_bytes = fs::metadata(src_zip).map(|m| m.len()).unwrap_or(0);
    let mut archive = ZipArchive::new(file)
        .map_err(|e| CloudError::InvalidData(format!("open zip {}: {e}", src_zip.display())))?;

    // Pass 1: validate all entries before mutating disk.
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| CloudError::InvalidData(format!("read zip entry #{i}: {e}")))?;
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(CloudError::InvalidData(format!(
                "Unsafe zip entry path in {}: {:?}",
                src_zip.display(),
                entry.name()
            )));
        };
        if !entry.is_dir() && !is_valid_backup_archive_rel_path(&rel_path) {
            return Err(CloudError::InvalidData(format!(
                "Unsupported entry in backup archive: {}",
                rel_path.display()
            )));
        }
    }

    fs::create_dir_all(backup_root)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", backup_root.display())))?;

    // Pass 2: merge entries, creating a safety backup if an existing latest.zip is replaced.
    let mut file_count = 0u64;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| CloudError::InvalidData(format!("read zip entry #{i}: {e}")))?;
        let Some(rel_path) = entry.enclosed_name() else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let out_path = backup_root.join(&rel_path);
        if out_path.is_file()
            && out_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == LOCAL_SAVES_ARCHIVE_NAME)
        {
            if let Some(saves_dir) = out_path.parent() {
                let safety_dir = saves_dir.join("safety");
                fs::create_dir_all(&safety_dir)
                    .map_err(|e| CloudError::Io(format!("create {}: {e}", safety_dir.display())))?;
                let safety_copy = safety_dir.join(format!("import-prev-{now_ms}.zip"));
                fs::copy(&out_path, &safety_copy).map_err(|e| {
                    CloudError::Io(format!(
                        "copy safety snapshot {} -> {}: {e}",
                        out_path.display(),
                        safety_copy.display()
                    ))
                })?;
                // Prune oldest zip snapshots beyond safety_retention.
                if let Ok(entries) = fs::read_dir(&safety_dir) {
                    let mut zips: Vec<(std::time::SystemTime, PathBuf)> = entries
                        .flatten()
                        .filter_map(|e| {
                            let p = e.path();
                            if p.is_file()
                                && p.extension()
                                    .and_then(|x| x.to_str())
                                    .is_some_and(|x| x.eq_ignore_ascii_case("zip"))
                            {
                                let mt = e
                                    .metadata()
                                    .ok()
                                    .and_then(|m| m.modified().ok())
                                    .unwrap_or(std::time::UNIX_EPOCH);
                                Some((mt, p))
                            } else {
                                None
                            }
                        })
                        .collect();
                    zips.sort_by_key(|b| std::cmp::Reverse(b.0));
                    for (_, old) in zips.into_iter().skip(safety_retention.max(1)) {
                        let _ = fs::remove_file(old);
                    }
                }
            }
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| CloudError::Io(format!("create {}: {e}", parent.display())))?;
        }
        let mut out_file = File::create(&out_path)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", out_path.display())))?;
        io::copy(&mut entry, &mut out_file)
            .map_err(|e| CloudError::Io(format!("extract {}: {e}", out_path.display())))?;
        file_count = file_count.saturating_add(1);
    }

    Ok(BackupArchiveReport {
        path: src_zip.to_string_lossy().into_owned(),
        file_count,
        archive_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::types::SavePathSource;
    use tempfile::TempDir;

    fn sample_meta() -> SaveMachineMeta {
        SaveMachineMeta {
            app_id: 620,
            ludusavi_game_name: Some("Portal 2".to_string()),
            source_user_profile: "C:/Users/Alice".to_string(),
            source_steam_root: "C:/Steam".to_string(),
            source_account_id: Some("123".to_string()),
            updated_at: 1_700_000_000,
            content_sha256: "abc".to_string(),
            machine_id: "pc-a".to_string(),
            save_source: SavePathSource::Ludusavi,
            custom_save_paths: Vec::new(),
            machine_name: Some("DESKTOP-A".to_string()),
            file_count: Some(2),
            total_bytes: Some(11),
            game_name: Some("Portal 2".to_string()),
            has_aether_artifacts: true,
            aether_sha256: None,
        }
    }

    #[test]
    fn pack_and_unpack_roundtrip_is_deterministic_and_lists_top_dirs() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("Portal 2").join("drive-C")).unwrap();
        fs::write(
            src.join("Portal 2").join("mapping.yaml"),
            b"name: Portal 2\n",
        )
        .unwrap();
        fs::write(
            src.join("Portal 2").join("drive-C").join("slot0.sav"),
            b"save-data",
        )
        .unwrap();

        let zip_a = tmp.path().join("a.zip");
        let zip_b = tmp.path().join("b.zip");
        let sum_a = pack_dir_to_zip(&src, &zip_a).unwrap();
        let sum_b = pack_dir_to_zip(&src, &zip_b).unwrap();

        assert_eq!(sum_a.content_sha256, sum_b.content_sha256);
        assert_eq!(sum_a.file_count, 2);
        assert_eq!(sum_a.uncompressed_bytes, 24);
        assert!(sum_a.archive_bytes > 0);
        assert_eq!(fs::read(&zip_a).unwrap(), fs::read(&zip_b).unwrap());

        let dst = tmp.path().join("dst");
        let top_dirs = unpack_zip_to_dir(&zip_a, &dst).unwrap();
        assert_eq!(top_dirs, vec!["Portal 2".to_string()]);
        assert_eq!(
            fs::read(dst.join("Portal 2").join("drive-C").join("slot0.sav")).unwrap(),
            b"save-data"
        );
    }

    #[test]
    fn unpack_rejects_zip_slip_entries() {
        let tmp = TempDir::new().unwrap();
        let bad_zip = tmp.path().join("evil.zip");
        {
            let file = File::create(&bad_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("../escape.txt", deterministic_zip_options())
                .unwrap();
            zip.write_all(b"boom").unwrap();
            zip.finish().unwrap();
        }
        let dst = tmp.path().join("out");
        let err = unpack_zip_to_dir(&bad_zip, &dst).unwrap_err();
        assert!(matches!(err, CloudError::InvalidData(_)));
        assert!(!tmp.path().join("escape.txt").exists());
    }

    #[test]
    fn write_and_read_local_save_backup_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let backup_root = tmp.path().join("backup");
        let saves_dir = backup_root.join("620").join("saves");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(staging.join("Portal 2")).unwrap();
        fs::write(staging.join("Portal 2").join("save.dat"), b"hello world").unwrap();

        let meta = sample_meta();
        let summary = write_local_save_backup(&saves_dir, &staging, &meta).unwrap();
        let loaded = read_local_save_info(&backup_root, 620).expect("local backup info");
        assert_eq!(loaded.archive_bytes, summary.archive_bytes);
        assert_eq!(loaded.updated_at, 1_700_000_000);
        assert_eq!(loaded.meta.machine_name.as_deref(), Some("DESKTOP-A"));
    }

    #[test]
    fn export_and_import_backup_root_roundtrip_and_safety_snapshot() {
        let tmp = TempDir::new().unwrap();
        let src_backup = tmp.path().join("src_backup");
        fs::create_dir_all(src_backup.join("620").join("lua")).unwrap();
        fs::create_dir_all(src_backup.join("620").join("saves")).unwrap();
        fs::create_dir_all(src_backup.join("playtime")).unwrap();
        fs::write(
            src_backup.join("620").join("lua").join("620.lua"),
            b"addappid(620)\n",
        )
        .unwrap();
        fs::write(
            src_backup.join("620").join("saves").join("latest.zip"),
            b"new-zip",
        )
        .unwrap();
        fs::write(
            src_backup.join("playtime").join("UserPlaytime_1.json"),
            b"{}",
        )
        .unwrap();

        let archive_path = tmp.path().join("export.zip");
        let export_rep = export_backup_root_to_zip(&src_backup, &archive_path).unwrap();
        assert_eq!(export_rep.file_count, 3);
        assert!(export_rep.archive_bytes > 0);

        let dst_backup = tmp.path().join("dst_backup");
        fs::create_dir_all(dst_backup.join("620").join("saves")).unwrap();
        fs::write(
            dst_backup.join("620").join("saves").join("latest.zip"),
            b"old-zip",
        )
        .unwrap();

        let import_rep = import_backup_archive_into_root(&archive_path, &dst_backup, 5).unwrap();
        assert_eq!(import_rep.file_count, 3);
        assert_eq!(
            fs::read(dst_backup.join("620").join("saves").join("latest.zip")).unwrap(),
            b"new-zip"
        );
        // Existing latest.zip was preserved in saves/safety/.
        let safety_entries: Vec<_> =
            fs::read_dir(dst_backup.join("620").join("saves").join("safety"))
                .unwrap()
                .flatten()
                .collect();
        assert_eq!(safety_entries.len(), 1);
    }

    #[test]
    fn import_rejects_unrecognized_top_level_entries() {
        let tmp = TempDir::new().unwrap();
        let bad_zip = tmp.path().join("bad_backup.zip");
        {
            let file = File::create(&bad_zip).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("random_dir/file.txt", deterministic_zip_options())
                .unwrap();
            zip.write_all(b"nope").unwrap();
            zip.finish().unwrap();
        }
        let dst = tmp.path().join("dst");
        let err = import_backup_archive_into_root(&bad_zip, &dst, 5).unwrap_err();
        assert!(matches!(err, CloudError::InvalidData(_)));
    }

    #[test]
    fn fetch_remote_index_fails_closed_on_corrupt_json_and_unsupported_version() {
        use crate::cloud::runner::ProcessOutput;

        struct WritingRunner {
            payload: Vec<u8>,
        }
        impl ProcessRunner for WritingRunner {
            fn run(
                &self,
                _program: &Path,
                args: &[String],
                _cwd: Option<&Path>,
            ) -> Result<ProcessOutput, String> {
                // `copyto <src> <dst>` — destination is args[4] after `--config <cfg> copyto <src>`.
                if let Some(pos) = args.iter().position(|a| a == "copyto") {
                    if let Some(dst) = args.get(pos + 2) {
                        fs::write(dst, &self.payload).unwrap();
                    }
                }
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        let tmp = TempDir::new().unwrap();
        let cfg = tmp.path().join("rclone.conf");
        let staging = tmp.path().join("staging");

        let corrupt_adapter = RcloneAdapter::new(
            PathBuf::from("rclone.exe"),
            cfg.clone(),
            WritingRunner {
                payload: b"{not-valid-json".to_vec(),
            },
        );
        let err = fetch_remote_index(&corrupt_adapter, "remote:AetherCloud", &staging).unwrap_err();
        assert!(matches!(err, CloudError::InvalidData(_)));

        let future_ver_adapter = RcloneAdapter::new(
            PathBuf::from("rclone.exe"),
            cfg,
            WritingRunner {
                payload: br#"{"version":99,"apps":{}}"#.to_vec(),
            },
        );
        let err =
            fetch_remote_index(&future_ver_adapter, "remote:AetherCloud", &staging).unwrap_err();
        assert!(matches!(err, CloudError::InvalidData(_)));
    }

    #[test]
    fn commit_shared_remote_index_entry_rolls_back_on_upload_failure() {
        use crate::cloud::runner::ProcessOutput;

        struct FailingRunner;
        impl ProcessRunner for FailingRunner {
            fn run(
                &self,
                _program: &Path,
                _args: &[String],
                _cwd: Option<&Path>,
            ) -> Result<ProcessOutput, String> {
                Ok(ProcessOutput {
                    status_code: Some(1),
                    stdout: String::new(),
                    stderr: "network timeout".to_string(),
                })
            }
        }

        let tmp = TempDir::new().unwrap();
        let adapter = RcloneAdapter::new(
            PathBuf::from("rclone.exe"),
            tmp.path().join("rclone.conf"),
            FailingRunner,
        );
        let mut old_meta = sample_meta();
        old_meta.app_id = 620;
        old_meta.updated_at = 100;
        old_meta.content_sha256 = "old-sha".into();
        let new_meta = SaveMachineMeta {
            updated_at: 200,
            content_sha256: "new-sha".into(),
            ..old_meta.clone()
        };
        let mut shared = RemoteCloudIndex::default();
        shared.apps.insert(620, old_meta.clone());

        let err = commit_shared_remote_index_entry(
            &adapter,
            "remote:AetherCloud",
            tmp.path(),
            &mut shared,
            new_meta,
        )
        .unwrap_err();
        assert!(matches!(err, CloudError::ProcessFailed { .. }));
        // In-memory index must roll back to the previous committed entry.
        assert_eq!(shared.apps.get(&620), Some(&old_meta));
    }

    #[test]
    fn concurrent_fetch_and_upload_use_distinct_temp_paths() {
        use crate::cloud::runner::ProcessOutput;
        use std::sync::{Arc, Barrier, Mutex};

        struct BarrierFetchRunner {
            barrier: Arc<Barrier>,
            paths: Arc<Mutex<Vec<String>>>,
        }
        impl ProcessRunner for BarrierFetchRunner {
            fn run(
                &self,
                _program: &Path,
                args: &[String],
                _cwd: Option<&Path>,
            ) -> Result<ProcessOutput, String> {
                if let Some(pos) = args.iter().position(|a| a == "copyto") {
                    if let Some(dst) = args.get(pos + 2) {
                        fs::write(dst, br#"{"version":1,"apps":{}}"#).unwrap();
                        self.paths.lock().unwrap().push(dst.clone());
                    }
                }
                // Hold both callers until both have written their temp file so a
                // shared filename deterministically collides on read/remove.
                self.barrier.wait();
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        let tmp = TempDir::new().unwrap();
        let cfg = tmp.path().join("rclone.conf");
        let staging = tmp.path().join("staging");
        let barrier = Arc::new(Barrier::new(2));
        let fetch_paths = Arc::new(Mutex::new(Vec::new()));

        let handles: Vec<_> = (0..2)
            .map(|_| {
                let cfg = cfg.clone();
                let staging = staging.clone();
                let barrier = Arc::clone(&barrier);
                let paths = Arc::clone(&fetch_paths);
                std::thread::spawn(move || {
                    let adapter = RcloneAdapter::new(
                        PathBuf::from("rclone.exe"),
                        cfg,
                        BarrierFetchRunner { barrier, paths },
                    );
                    fetch_remote_index(&adapter, "remote:AetherCloud", &staging)
                })
            })
            .collect();

        for h in handles {
            let index = h.join().unwrap().expect("concurrent fetch must succeed");
            assert_eq!(index.version, 1);
        }
        let recorded = fetch_paths.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_ne!(
            recorded[0], recorded[1],
            "concurrent fetches must not share a temp path"
        );

        // Upload must also allocate distinct temp paths per call.
        struct RecordingUploadRunner {
            paths: Arc<Mutex<Vec<String>>>,
        }
        impl ProcessRunner for RecordingUploadRunner {
            fn run(
                &self,
                _program: &Path,
                args: &[String],
                _cwd: Option<&Path>,
            ) -> Result<ProcessOutput, String> {
                if let Some(pos) = args.iter().position(|a| a == "copyto") {
                    if let Some(src) = args.get(pos + 1) {
                        self.paths.lock().unwrap().push(src.clone());
                    }
                }
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
        let upload_paths = Arc::new(Mutex::new(Vec::new()));
        let upload_adapter = RcloneAdapter::new(
            PathBuf::from("rclone.exe"),
            cfg,
            RecordingUploadRunner {
                paths: Arc::clone(&upload_paths),
            },
        );
        let index = RemoteCloudIndex::default();
        upload_remote_index(&upload_adapter, "remote:AetherCloud", &staging, &index).unwrap();
        upload_remote_index(&upload_adapter, "remote:AetherCloud", &staging, &index).unwrap();
        let recorded_uploads = upload_paths.lock().unwrap();
        assert_eq!(recorded_uploads.len(), 2);
        assert_ne!(
            recorded_uploads[0], recorded_uploads[1],
            "consecutive/concurrent uploads must not share a temp path"
        );
    }
}
