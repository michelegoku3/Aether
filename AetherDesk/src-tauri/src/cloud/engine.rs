//! Cloud Saves sync orchestrator (`AppSyncPhase`), guard enforcement,
//! hierarchical lock ordering, and conflict detection.
//!
//! Lock hierarchy (never invert):
//! 1. `CLOUD_PROCESS_FILE_LOCK` (inter-process file lock, Commit 7)
//! 2. `CLOUD_CONFIG_LOCK` (async mutex over `rclone.conf` and `ludusavi/config.yaml`)
//! 3. `PLAYTIME_GLOBAL_LOCK` (async mutex over `UserPlaytime_<account>.json` and `localconfig.vdf`)
//! 4. `core::game_mutations::acquire` (per-app mutation lock)

use crate::cloud::state::{AppCloudState, CloudConflictInfo, CloudSyncState};
use crate::cloud::types::{
    AppSyncPhase, CloudConflictResolution, CloudError, CloudSyncDirection, SaveMachineMeta,
};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use tokio::sync::Mutex;

/// Async mutex serializing mutations to `rclone.conf` and `ludusavi/config.yaml`.
pub static CLOUD_CONFIG_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

/// Async mutex serializing mutations to `UserPlaytime_<account>.json` and `localconfig.vdf`.
pub static PLAYTIME_GLOBAL_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

/// Artifact inclusion flags controlling guards and sync scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncScopeFlags {
    pub include_saves: bool,
    pub include_achievements: bool,
    pub include_playtime: bool,
    pub include_lua_manifests: bool,
}

impl Default for SyncScopeFlags {
    fn default() -> Self {
        Self {
            include_saves: true,
            include_achievements: true,
            include_playtime: true,
            include_lua_manifests: true,
        }
    }
}

/// Result returned by a single-app backup or restore execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRunResult {
    pub app_id: u32,
    pub phase: AppSyncPhase,
    pub direction: CloudSyncDirection,
    pub conflict: Option<CloudConflictInfo>,
    pub synced_at: Option<u64>,
    pub message: String,
}

/// Evaluates runtime guards before a backup or restore begins.
///
/// - A running game always blocks both backup and restore.
/// - A running Steam process blocks restore ONLY when achievements or playtime
///   are included and `allow_steam_kill` is false; restoring saves-only while
///   Steam is open is permitted.
pub fn evaluate_sync_guards(
    app_id: u32,
    direction: CloudSyncDirection,
    scope: SyncScopeFlags,
    allow_steam_kill: bool,
    is_game_running: bool,
    is_steam_running: bool,
) -> Result<(), (AppSyncPhase, CloudError)> {
    if is_game_running {
        return Err((
            AppSyncPhase::BlockedGameRunning,
            CloudError::GameRunning {
                app_id,
                detail: format!("Close game {app_id} before syncing cloud saves."),
            },
        ));
    }

    let needs_steam_closed = direction == CloudSyncDirection::Restore
        && (scope.include_achievements || scope.include_playtime);
    if needs_steam_closed && is_steam_running && !allow_steam_kill {
        return Err((
            AppSyncPhase::BlockedSteamRunning,
            CloudError::SteamRunning(
                "Steam must be closed before restoring achievements or playtime.".to_string(),
            ),
        ));
    }

    Ok(())
}

/// Detects whether remote saves have diverged from the last checkpoint synced
/// by this machine.
///
/// A conflict occurs when a remote metadata record exists, its `content_sha256`
/// differs from our local staging hash, AND our local `last_synced_sha` does
/// not match the remote hash (meaning another machine pushed since our last sync).
pub fn detect_save_conflict(
    app_id: u32,
    local_state: Option<&AppCloudState>,
    local_sha256: &str,
    local_updated_at: u64,
    local_machine_id: &str,
    remote_meta: Option<&SaveMachineMeta>,
) -> Option<CloudConflictInfo> {
    let remote = remote_meta?;
    if remote.content_sha256.is_empty() || remote.content_sha256 == local_sha256 {
        return None;
    }

    let last_synced = local_state.and_then(|s| s.last_synced_sha.as_deref());
    if last_synced == Some(remote.content_sha256.as_str()) {
        return None;
    }

    Some(CloudConflictInfo {
        app_id,
        local_sha256: local_sha256.to_string(),
        local_updated_at,
        local_machine_id: local_machine_id.to_string(),
        remote_sha256: remote.content_sha256.clone(),
        remote_updated_at: remote.updated_at,
        remote_machine_id: remote.machine_id.clone(),
    })
}

/// Applies the outcome of a sync or conflict resolution to `CloudSyncState`.
pub fn record_sync_checkpoint(
    state: &mut CloudSyncState,
    app_id: u32,
    ludusavi_game_name: Option<String>,
    synced_sha: String,
    synced_at: u64,
    direction: CloudSyncDirection,
) {
    let entry = state.apps.entry(app_id).or_insert_with(|| AppCloudState {
        app_id,
        ..Default::default()
    });
    if ludusavi_game_name.is_some() {
        entry.ludusavi_game_name = ludusavi_game_name;
    }
    entry.last_synced_sha = Some(synced_sha);
    entry.last_synced_at = Some(synced_at);
    entry.last_direction = Some(direction);
    entry.pending_conflict = None;
}

/// Records a sync checkpoint for Aether-only artifacts without overwriting
/// the last synced save hash.
pub fn record_artifact_sync_checkpoint(
    state: &mut CloudSyncState,
    app_id: u32,
    ludusavi_game_name: Option<String>,
    synced_at: u64,
    direction: CloudSyncDirection,
) {
    let entry = state.apps.entry(app_id).or_insert_with(|| AppCloudState {
        app_id,
        ..Default::default()
    });
    if ludusavi_game_name.is_some() {
        entry.ludusavi_game_name = ludusavi_game_name;
    }
    entry.last_synced_at = Some(synced_at);
    entry.last_direction = Some(direction);
}

/// Records a pending conflict in `CloudSyncState` so the UI can surface it.
pub fn record_pending_conflict(state: &mut CloudSyncState, conflict: CloudConflictInfo) {
    let app_id = conflict.app_id;
    let entry = state.apps.entry(app_id).or_insert_with(|| AppCloudState {
        app_id,
        ..Default::default()
    });
    entry.pending_conflict = Some(conflict);
}

/// Resolves a conflict decision on `CloudSyncState`, returning the winning SHA
/// and direction to execute.
pub fn plan_conflict_resolution(
    state: &mut CloudSyncState,
    app_id: u32,
    resolution: CloudConflictResolution,
    now_unix: u64,
) -> Result<(CloudSyncDirection, String), CloudError> {
    let conflict = state
        .apps
        .get(&app_id)
        .and_then(|s| s.pending_conflict.clone())
        .ok_or_else(|| {
            CloudError::InvalidData(format!("No pending conflict recorded for app {app_id}."))
        })?;

    match resolution {
        CloudConflictResolution::KeepLocal => {
            let sha = conflict.local_sha256;
            record_sync_checkpoint(
                state,
                app_id,
                None,
                sha.clone(),
                now_unix,
                CloudSyncDirection::Backup,
            );
            Ok((CloudSyncDirection::Backup, sha))
        }
        CloudConflictResolution::UseRemote => {
            let sha = conflict.remote_sha256;
            record_sync_checkpoint(
                state,
                app_id,
                None,
                sha.clone(),
                now_unix,
                CloudSyncDirection::Restore,
            );
            Ok((CloudSyncDirection::Restore, sha))
        }
    }
}

/// Returns `true` if `dir` exists and contains at least one regular file
/// anywhere in its subtree.
pub fn dir_has_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            return true;
        }
        if path.is_dir() && dir_has_files(&path) {
            return true;
        }
    }
    false
}

/// Computes a deterministic SHA-256 digest over all files inside `dir`
/// (sorted by relative path).
pub fn hash_directory_contents(dir: &Path) -> Result<String, CloudError> {
    let mut files = Vec::new();
    collect_files_sorted(dir, dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (rel, full_path) in files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        let bytes = fs::read(&full_path)
            .map_err(|e| CloudError::Io(format!("read {}: {e}", full_path.display())))?;
        hasher.update(bytes.len().to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_files_sorted(
    root: &Path,
    current: &Path,
    out: &mut Vec<(String, std::path::PathBuf)>,
) -> Result<(), CloudError> {
    if !current.is_dir() {
        return Ok(());
    }
    let entries = fs::read_dir(current)
        .map_err(|e| CloudError::Io(format!("read_dir {}: {e}", current.display())))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_sorted(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::state::{load_or_init_state, save_state};
    use tempfile::TempDir;

    #[test]
    fn guards_block_running_game_and_allow_saves_only_restore_while_steam_running() {
        let all_scope = SyncScopeFlags::default();
        let saves_only = SyncScopeFlags {
            include_saves: true,
            include_achievements: false,
            include_playtime: false,
            include_lua_manifests: false,
        };

        // Game running blocks both backup and restore.
        let (phase, err) = evaluate_sync_guards(
            620,
            CloudSyncDirection::Backup,
            all_scope,
            false,
            true,
            false,
        )
        .unwrap_err();
        assert_eq!(phase, AppSyncPhase::BlockedGameRunning);
        assert!(err.to_string().starts_with("GAME_RUNNING:"));

        let (phase, _) = evaluate_sync_guards(
            620,
            CloudSyncDirection::Restore,
            saves_only,
            true,
            true,
            false,
        )
        .unwrap_err();
        assert_eq!(phase, AppSyncPhase::BlockedGameRunning);

        // Steam running blocks restore with achievements/playtime when allow_steam_kill == false.
        let (phase, err) = evaluate_sync_guards(
            620,
            CloudSyncDirection::Restore,
            all_scope,
            false,
            false,
            true,
        )
        .unwrap_err();
        assert_eq!(phase, AppSyncPhase::BlockedSteamRunning);
        assert!(err.to_string().starts_with("STEAM_RUNNING:"));

        // Steam running is allowed when allow_steam_kill == true.
        assert!(evaluate_sync_guards(
            620,
            CloudSyncDirection::Restore,
            all_scope,
            true,
            false,
            true,
        )
        .is_ok());

        // Steam running is allowed for saves-only restore even with allow_steam_kill == false.
        assert!(evaluate_sync_guards(
            620,
            CloudSyncDirection::Restore,
            saves_only,
            false,
            false,
            true,
        )
        .is_ok());
    }

    #[test]
    fn multi_pc_conflict_detection_and_resolution_updates_state() {
        let tmp = TempDir::new().unwrap();
        let mut pc_a = load_or_init_state(tmp.path()).unwrap();
        pc_a.machine_id = "pc-a".to_string();

        // PC A pushes sha1.
        record_sync_checkpoint(
            &mut pc_a,
            620,
            Some("Portal 2".to_string()),
            "sha1".to_string(),
            1000,
            CloudSyncDirection::Backup,
        );

        // PC B pushes sha2 remotely.
        let remote_from_b = SaveMachineMeta {
            app_id: 620,
            ludusavi_game_name: Some("Portal 2".to_string()),
            source_user_profile: "C:/Users/B".to_string(),
            source_steam_root: "C:/Steam".to_string(),
            source_account_id: Some("2".to_string()),
            updated_at: 2000,
            content_sha256: "sha2".to_string(),
            machine_id: "pc-b".to_string(),
            save_source: crate::cloud::types::SavePathSource::Ludusavi,
            custom_save_paths: Vec::new(),
        };

        // PC A modifies locally (sha3) and tries to push -> Conflict!
        let conflict = detect_save_conflict(
            620,
            pc_a.apps.get(&620),
            "sha3",
            2500,
            &pc_a.machine_id,
            Some(&remote_from_b),
        )
        .expect("divergence must produce conflict");
        assert_eq!(conflict.local_sha256, "sha3");
        assert_eq!(conflict.remote_sha256, "sha2");
        assert_eq!(conflict.remote_machine_id, "pc-b");

        record_pending_conflict(&mut pc_a, conflict);
        save_state(tmp.path(), &pc_a).unwrap();

        // Resolving KeepLocal -> Backup with sha3 and clears pending_conflict.
        let mut keep_local_state = load_or_init_state(tmp.path()).unwrap();
        let (dir, winning_sha) = plan_conflict_resolution(
            &mut keep_local_state,
            620,
            CloudConflictResolution::KeepLocal,
            3000,
        )
        .unwrap();
        assert_eq!(dir, CloudSyncDirection::Backup);
        assert_eq!(winning_sha, "sha3");
        assert_eq!(
            keep_local_state.apps[&620].last_synced_sha.as_deref(),
            Some("sha3")
        );
        assert!(keep_local_state.apps[&620].pending_conflict.is_none());

        // Resolving UseRemote -> Restore with sha2 and clears pending_conflict.
        let mut use_remote_state = load_or_init_state(tmp.path()).unwrap();
        let (dir, winning_sha) = plan_conflict_resolution(
            &mut use_remote_state,
            620,
            CloudConflictResolution::UseRemote,
            3000,
        )
        .unwrap();
        assert_eq!(dir, CloudSyncDirection::Restore);
        assert_eq!(winning_sha, "sha2");
        assert_eq!(
            use_remote_state.apps[&620].last_synced_sha.as_deref(),
            Some("sha2")
        );
        assert!(use_remote_state.apps[&620].pending_conflict.is_none());
    }

    #[test]
    fn dir_has_files_detects_missing_empty_and_populated_trees() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("missing");
        assert!(!dir_has_files(&missing));

        let empty_dir = tmp.path().join("empty");
        fs::create_dir_all(empty_dir.join("nested")).unwrap();
        assert!(!dir_has_files(&empty_dir));

        fs::write(empty_dir.join("nested").join("save.zip"), b"data").unwrap();
        assert!(dir_has_files(&empty_dir));
    }

    #[test]
    fn record_artifact_sync_checkpoint_preserves_existing_save_sha() {
        let tmp = TempDir::new().unwrap();
        let mut state = load_or_init_state(tmp.path()).unwrap();
        record_sync_checkpoint(
            &mut state,
            620,
            Some("Portal 2".to_string()),
            "save-sha-1".to_string(),
            1000,
            CloudSyncDirection::Backup,
        );

        record_artifact_sync_checkpoint(&mut state, 620, None, 2000, CloudSyncDirection::Backup);

        let app = &state.apps[&620];
        assert_eq!(app.last_synced_sha.as_deref(), Some("save-sha-1"));
        assert_eq!(app.last_synced_at, Some(2000));
        assert_eq!(app.ludusavi_game_name.as_deref(), Some("Portal 2"));
    }
}
