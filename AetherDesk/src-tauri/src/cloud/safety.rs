//! Pre-restore local safety snapshots stored as compressed `.zip` archives with
//! configurable per-game retention.
//!
//! Snapshots live under `<AetherData>/backup/<app_id>/saves/safety/<snapshot_id>.zip`
//! and capture local saves staging, achievement backups, playtime mirror, and Lua
//! backups before any restore mutates the machine.

use crate::cloud::archive::{read_zip_entry_bytes, unpack_zip_to_dir, write_zip_from_sources};
use crate::cloud::types::CloudError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default number of pre-restore safety snapshots retained per AppID.
pub const DEFAULT_SAFETY_SNAPSHOTS: usize = 5;

/// Metadata describing a single local safety snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SafetyBackupInfo {
    pub snapshot_id: String,
    pub app_id: u32,
    pub created_at: u64,
    pub size_bytes: u64,
}

/// Optional local sources captured into a safety snapshot before restore.
#[derive(Debug, Clone, Default)]
pub struct SafetySnapshotSources {
    pub saves_dir: Option<PathBuf>,
    pub achievements_dir: Option<PathBuf>,
    pub lua_dir: Option<PathBuf>,
    pub playtime_file: Option<PathBuf>,
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<u64, CloudError> {
    if !src.is_dir() {
        return Ok(0);
    }
    fs::create_dir_all(dst)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", dst.display())))?;
    let mut total = 0u64;
    let entries = fs::read_dir(src)
        .map_err(|e| CloudError::Io(format!("read_dir {}: {e}", src.display())))?;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            total = total.saturating_add(copy_dir_recursive(&src_path, &dst_path)?);
        } else if src_path.is_file() {
            let bytes = fs::copy(&src_path, &dst_path).map_err(|e| {
                CloudError::Io(format!(
                    "copy {} -> {}: {e}",
                    src_path.display(),
                    dst_path.display()
                ))
            })?;
            total = total.saturating_add(bytes);
        }
    }
    Ok(total)
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Creates a new `.zip` safety snapshot for `app_id` inside `safety_dir` and
/// rotates old snapshots to keep at most `max_keep` per game.
pub fn create_safety_snapshot_with_retention(
    safety_dir: &Path,
    app_id: u32,
    sources: &SafetySnapshotSources,
    max_keep: usize,
) -> Result<SafetyBackupInfo, CloudError> {
    let created_at = now_secs();
    let snapshot_id = format!("snap-{}", now_millis());
    create_safety_snapshot_with_id(
        safety_dir,
        app_id,
        &snapshot_id,
        created_at,
        sources,
        max_keep,
    )
}

/// Creates a new `.zip` safety snapshot with the default retention count.
pub fn create_safety_snapshot(
    safety_dir: &Path,
    app_id: u32,
    sources: &SafetySnapshotSources,
) -> Result<SafetyBackupInfo, CloudError> {
    create_safety_snapshot_with_retention(safety_dir, app_id, sources, DEFAULT_SAFETY_SNAPSHOTS)
}

/// Deterministic variant used by tests to control snapshot IDs, timestamps, and retention.
pub fn create_safety_snapshot_with_id(
    safety_dir: &Path,
    app_id: u32,
    snapshot_id: &str,
    created_at: u64,
    sources: &SafetySnapshotSources,
    max_keep: usize,
) -> Result<SafetyBackupInfo, CloudError> {
    fs::create_dir_all(safety_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", safety_dir.display())))?;

    let mut dir_sources: Vec<(&str, &Path)> = Vec::new();
    if let Some(saves) = &sources.saves_dir {
        if saves.is_dir() {
            dir_sources.push(("saves", saves.as_path()));
        }
    }
    if let Some(ach) = &sources.achievements_dir {
        if ach.is_dir() {
            dir_sources.push(("achievements", ach.as_path()));
        }
    }
    if let Some(lua) = &sources.lua_dir {
        if lua.is_dir() {
            dir_sources.push(("lua", lua.as_path()));
        }
    }
    if let Some(pt) = &sources.playtime_file {
        if pt.is_file() {
            dir_sources.push(("playtime", pt.as_path()));
        }
    }

    let draft_info = SafetyBackupInfo {
        snapshot_id: snapshot_id.to_string(),
        app_id,
        created_at,
        size_bytes: 0,
    };
    let meta_bytes = serde_json::to_vec_pretty(&draft_info)
        .map_err(|e| CloudError::InvalidData(format!("serialize safety metadata: {e}")))?;

    let zip_path = safety_dir.join(format!("{snapshot_id}.zip"));
    let archive_bytes =
        write_zip_from_sources(&zip_path, &dir_sources, &[("meta.json", &meta_bytes)])?;

    let info = SafetyBackupInfo {
        snapshot_id: snapshot_id.to_string(),
        app_id,
        created_at,
        size_bytes: archive_bytes,
    };

    rotate_safety_snapshots(safety_dir, max_keep.max(1));
    Ok(info)
}

/// Lists `.zip` safety snapshots in `safety_dir`, ordered newest first.
pub fn list_safety_snapshots(safety_dir: &Path, app_id: u32) -> Vec<SafetyBackupInfo> {
    let Ok(entries) = fs::read_dir(safety_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_zip = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        if !is_zip {
            continue;
        }
        let Some(snapshot_id) = path
            .file_stem()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let parsed = read_zip_entry_bytes(&path, "meta.json")
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<SafetyBackupInfo>(&b).ok());
        if let Some(mut info) = parsed {
            info.size_bytes = size_bytes;
            items.push(info);
        } else {
            items.push(SafetyBackupInfo {
                snapshot_id,
                app_id,
                created_at: 0,
                size_bytes,
            });
        }
    }
    items.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.snapshot_id.cmp(&a.snapshot_id))
    });
    items
}

fn rotate_safety_snapshots(safety_dir: &Path, max_keep: usize) {
    let Ok(entries) = fs::read_dir(safety_dir) else {
        return;
    };
    let mut snaps: Vec<(u64, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let is_zip = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
            if !is_zip {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let created_at = read_zip_entry_bytes(&path, "meta.json")
                .ok()
                .flatten()
                .and_then(|b| serde_json::from_slice::<SafetyBackupInfo>(&b).ok())
                .map_or(0, |info| info.created_at);
            Some((created_at, id, path))
        })
        .collect();

    snaps.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old_path) in snaps.into_iter().skip(max_keep) {
        let _ = fs::remove_file(old_path);
    }
}

/// Restores a previously captured `.zip` safety snapshot back into
/// `<AetherData>/backup` and `<AetherData>/cloud/staging/saves`, returning the
/// sorted list of game directory names restored under `staging/saves`.
pub fn restore_safety_snapshot_files(
    safety_dir: &Path,
    data_root: &Path,
    app_id: u32,
    snapshot_id: &str,
) -> Result<Vec<String>, CloudError> {
    if snapshot_id.contains("..") || snapshot_id.contains('/') || snapshot_id.contains('\\') {
        return Err(CloudError::InvalidData(
            "Invalid safety snapshot ID.".to_string(),
        ));
    }
    let zip_path = safety_dir.join(format!("{snapshot_id}.zip"));
    if !zip_path.is_file() {
        return Err(CloudError::InvalidData(format!(
            "Safety snapshot {snapshot_id} not found for app {app_id}."
        )));
    }

    let tmp_dir = data_root
        .join("cloud")
        .join("staging")
        .join(format!("safety_extract_{app_id}_{}", now_millis()));
    let _ = fs::remove_dir_all(&tmp_dir);
    let extract_result = (|| -> Result<Vec<String>, CloudError> {
        unpack_zip_to_dir(&zip_path, &tmp_dir)?;

        let ach_src = tmp_dir.join("achievements");
        if ach_src.is_dir() {
            let ach_dst = data_root
                .join("backup")
                .join(app_id.to_string())
                .join("achievements");
            copy_dir_recursive(&ach_src, &ach_dst)?;
        }

        let lua_src = tmp_dir.join("lua");
        if lua_src.is_dir() {
            let lua_dst = data_root
                .join("backup")
                .join(app_id.to_string())
                .join("lua");
            copy_dir_recursive(&lua_src, &lua_dst)?;
        }

        let pt_src = tmp_dir.join("playtime");
        if pt_src.is_dir() {
            let pt_dst = data_root.join("backup").join("playtime");
            copy_dir_recursive(&pt_src, &pt_dst)?;
        }

        let mut restored_save_games = Vec::new();
        let saves_src = tmp_dir.join("saves");
        if saves_src.is_dir() {
            let saves_dst = data_root.join("cloud").join("staging").join("saves");
            copy_dir_recursive(&saves_src, &saves_dst)?;
            if let Ok(entries) = fs::read_dir(&saves_src) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            restored_save_games.push(name.to_string());
                        }
                    }
                }
            }
            restored_save_games.sort();
        }

        Ok(restored_save_games)
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    extract_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rotates_safety_snapshots_honoring_configured_retention() {
        let tmp = TempDir::new().unwrap();
        let safety_dir = tmp.path().join("620").join("saves").join("safety");
        let src_dir = tmp.path().join("src_ach");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("UserGameStats_1_620.json"), b"{}").unwrap();

        let sources = SafetySnapshotSources {
            achievements_dir: Some(src_dir),
            ..Default::default()
        };

        for idx in 1..=6u64 {
            create_safety_snapshot_with_id(
                &safety_dir,
                620,
                &format!("snap-{idx}"),
                1000 + idx,
                &sources,
                3,
            )
            .unwrap();
        }

        let listed = list_safety_snapshots(&safety_dir, 620);
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].snapshot_id, "snap-6");
        assert_eq!(listed[1].snapshot_id, "snap-5");
        assert_eq!(listed[2].snapshot_id, "snap-4");
        assert!(!safety_dir.join("snap-1.zip").exists());
        assert!(safety_dir.join("snap-6.zip").is_file());
    }

    #[test]
    fn restore_safety_snapshot_files_restores_backup_tree() {
        let tmp = TempDir::new().unwrap();
        let safety_dir = tmp.path().join("620").join("saves").join("safety");
        let data_root = tmp.path().join("AetherData");
        let src_lua = tmp.path().join("lua");
        fs::create_dir_all(&src_lua).unwrap();
        fs::write(src_lua.join("620.lua"), "addappid(620)\n").unwrap();

        let sources = SafetySnapshotSources {
            lua_dir: Some(src_lua),
            ..Default::default()
        };
        create_safety_snapshot_with_id(&safety_dir, 620, "snap-1", 1000, &sources, 5).unwrap();

        let restored_games =
            restore_safety_snapshot_files(&safety_dir, &data_root, 620, "snap-1").unwrap();
        assert!(restored_games.is_empty());
        let restored = data_root
            .join("backup")
            .join("620")
            .join("lua")
            .join("620.lua");
        assert_eq!(fs::read_to_string(restored).unwrap(), "addappid(620)\n");
    }

    #[test]
    fn restore_safety_snapshot_files_reports_restored_save_game_names() {
        let tmp = TempDir::new().unwrap();
        let safety_dir = tmp.path().join("620").join("saves").join("safety");
        let data_root = tmp.path().join("AetherData");
        let src_saves = tmp.path().join("saves");
        fs::create_dir_all(src_saves.join("Portal 2")).unwrap();
        fs::write(
            src_saves.join("Portal 2").join("mapping.yaml"),
            "name: Portal 2\n",
        )
        .unwrap();

        let sources = SafetySnapshotSources {
            saves_dir: Some(src_saves),
            ..Default::default()
        };
        create_safety_snapshot_with_id(&safety_dir, 620, "snap-1", 1000, &sources, 5).unwrap();

        let restored_games =
            restore_safety_snapshot_files(&safety_dir, &data_root, 620, "snap-1").unwrap();
        assert_eq!(restored_games, vec!["Portal 2".to_string()]);
        assert!(data_root
            .join("cloud")
            .join("staging")
            .join("saves")
            .join("Portal 2")
            .join("mapping.yaml")
            .is_file());
    }
}
