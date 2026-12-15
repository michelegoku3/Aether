//! Pre-restore local safety snapshots with automatic 3-snapshot rotation.
//!
//! Snapshots live under `<AetherData>/cloud/safety/<app_id>/<snapshot_id>/` and
//! capture local saves staging, achievement backups, playtime mirror, and Lua
//! backups before any cloud restore mutates the machine.

use crate::cloud::types::CloudError;
use crate::core::state_io::write_atomic;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of pre-restore safety snapshots retained per AppID.
pub const MAX_SAFETY_SNAPSHOTS: usize = 3;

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

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total = total.saturating_add(dir_size_bytes(&path));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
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

/// Creates a new safety snapshot for `app_id` and rotates old snapshots to keep
/// at most `MAX_SAFETY_SNAPSHOTS` (3) per game.
pub fn create_safety_snapshot(
    safety_root: &Path,
    app_id: u32,
    sources: &SafetySnapshotSources,
) -> Result<SafetyBackupInfo, CloudError> {
    let created_at = now_secs();
    let snapshot_id = format!("snap-{}", now_millis());
    create_safety_snapshot_with_id(safety_root, app_id, &snapshot_id, created_at, sources)
}

/// Deterministic variant used by tests to control snapshot IDs and timestamps.
pub fn create_safety_snapshot_with_id(
    safety_root: &Path,
    app_id: u32,
    snapshot_id: &str,
    created_at: u64,
    sources: &SafetySnapshotSources,
) -> Result<SafetyBackupInfo, CloudError> {
    let app_dir = safety_root.join(app_id.to_string());
    let snap_dir = app_dir.join(snapshot_id);
    fs::create_dir_all(&snap_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", snap_dir.display())))?;

    let mut size_bytes = 0u64;
    if let Some(saves) = &sources.saves_dir {
        size_bytes = size_bytes.saturating_add(copy_dir_recursive(saves, &snap_dir.join("saves"))?);
    }
    if let Some(ach) = &sources.achievements_dir {
        size_bytes =
            size_bytes.saturating_add(copy_dir_recursive(ach, &snap_dir.join("achievements"))?);
    }
    if let Some(lua) = &sources.lua_dir {
        size_bytes = size_bytes.saturating_add(copy_dir_recursive(lua, &snap_dir.join("lua"))?);
    }
    if let Some(pt) = &sources.playtime_file {
        if pt.is_file() {
            let dst_dir = snap_dir.join("playtime");
            fs::create_dir_all(&dst_dir)
                .map_err(|e| CloudError::Io(format!("create {}: {e}", dst_dir.display())))?;
            if let Some(name) = pt.file_name() {
                let bytes = fs::copy(pt, dst_dir.join(name))
                    .map_err(|e| CloudError::Io(format!("copy {}: {e}", pt.display())))?;
                size_bytes = size_bytes.saturating_add(bytes);
            }
        }
    }

    let info = SafetyBackupInfo {
        snapshot_id: snapshot_id.to_string(),
        app_id,
        created_at,
        size_bytes,
    };
    let meta_bytes = serde_json::to_vec_pretty(&info)
        .map_err(|e| CloudError::InvalidData(format!("serialize safety metadata: {e}")))?;
    write_atomic(&snap_dir.join("meta.json"), &meta_bytes)
        .map_err(|e| CloudError::Io(format!("write safety meta.json: {e}")))?;

    rotate_safety_snapshots(&app_dir, MAX_SAFETY_SNAPSHOTS);
    Ok(info)
}

/// Lists safety snapshots for `app_id`, ordered newest first.
pub fn list_safety_snapshots(safety_root: &Path, app_id: u32) -> Vec<SafetyBackupInfo> {
    let app_dir = safety_root.join(app_id.to_string());
    let Ok(entries) = fs::read_dir(&app_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(snapshot_id) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let meta_path = path.join("meta.json");
        let parsed = fs::read(&meta_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<SafetyBackupInfo>(&b).ok());
        if let Some(info) = parsed {
            items.push(info);
        } else {
            items.push(SafetyBackupInfo {
                snapshot_id,
                app_id,
                created_at: 0,
                size_bytes: dir_size_bytes(&path),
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

fn rotate_safety_snapshots(app_dir: &Path, max_keep: usize) {
    let Ok(entries) = fs::read_dir(app_dir) else {
        return;
    };
    let mut snaps: Vec<(u64, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let id = path.file_name()?.to_str()?.to_string();
            let created_at = fs::read(path.join("meta.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<SafetyBackupInfo>(&b).ok())
                .map_or(0, |info| info.created_at);
            Some((created_at, id, path))
        })
        .collect();

    snaps.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old_path) in snaps.into_iter().skip(max_keep) {
        let _ = fs::remove_dir_all(old_path);
    }
}

/// Restores a previously captured safety snapshot back into `<AetherData>/backup`
/// and `<AetherData>/cloud/staging/saves`, returning the sorted list of game
/// directory names restored under `staging/saves`.
pub fn restore_safety_snapshot_files(
    safety_root: &Path,
    data_root: &Path,
    app_id: u32,
    snapshot_id: &str,
) -> Result<Vec<String>, CloudError> {
    if snapshot_id.contains("..") || snapshot_id.contains('/') || snapshot_id.contains('\\') {
        return Err(CloudError::InvalidData(
            "Invalid safety snapshot ID.".to_string(),
        ));
    }
    let snap_dir = safety_root.join(app_id.to_string()).join(snapshot_id);
    if !snap_dir.is_dir() {
        return Err(CloudError::InvalidData(format!(
            "Safety snapshot {snapshot_id} not found for app {app_id}."
        )));
    }

    let ach_src = snap_dir.join("achievements");
    if ach_src.is_dir() {
        let ach_dst = data_root
            .join("backup")
            .join(app_id.to_string())
            .join("achievements");
        copy_dir_recursive(&ach_src, &ach_dst)?;
    }

    let lua_src = snap_dir.join("lua");
    if lua_src.is_dir() {
        let lua_dst = data_root
            .join("backup")
            .join(app_id.to_string())
            .join("lua");
        copy_dir_recursive(&lua_src, &lua_dst)?;
    }

    let pt_src = snap_dir.join("playtime");
    if pt_src.is_dir() {
        let pt_dst = data_root.join("backup").join("playtime");
        copy_dir_recursive(&pt_src, &pt_dst)?;
    }

    let mut restored_save_games = Vec::new();
    let saves_src = snap_dir.join("saves");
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rotates_safety_snapshots_keeping_three_most_recent() {
        let tmp = TempDir::new().unwrap();
        let safety_root = tmp.path().join("safety");
        let src_dir = tmp.path().join("src_ach");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("UserGameStats_1_620.json"), b"{}").unwrap();

        let sources = SafetySnapshotSources {
            achievements_dir: Some(src_dir),
            ..Default::default()
        };

        for idx in 1..=4u64 {
            create_safety_snapshot_with_id(
                &safety_root,
                620,
                &format!("snap-{idx}"),
                1000 + idx,
                &sources,
            )
            .unwrap();
        }

        let listed = list_safety_snapshots(&safety_root, 620);
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].snapshot_id, "snap-4");
        assert_eq!(listed[1].snapshot_id, "snap-3");
        assert_eq!(listed[2].snapshot_id, "snap-2");
        assert!(!safety_root.join("620").join("snap-1").exists());
    }

    #[test]
    fn restore_safety_snapshot_files_restores_backup_tree() {
        let tmp = TempDir::new().unwrap();
        let safety_root = tmp.path().join("safety");
        let data_root = tmp.path().join("AetherData");
        let src_lua = tmp.path().join("lua");
        fs::create_dir_all(&src_lua).unwrap();
        fs::write(src_lua.join("620.lua"), "addappid(620)\n").unwrap();

        let sources = SafetySnapshotSources {
            lua_dir: Some(src_lua),
            ..Default::default()
        };
        create_safety_snapshot_with_id(&safety_root, 620, "snap-1", 1000, &sources).unwrap();

        let restored_games =
            restore_safety_snapshot_files(&safety_root, &data_root, 620, "snap-1").unwrap();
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
        let safety_root = tmp.path().join("safety");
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
        create_safety_snapshot_with_id(&safety_root, 620, "snap-1", 1000, &sources).unwrap();

        let restored_games =
            restore_safety_snapshot_files(&safety_root, &data_root, 620, "snap-1").unwrap();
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
