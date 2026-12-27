//! Cloud Saves sync orchestrator (`AppSyncPhase`), guard enforcement,
//! hierarchical lock ordering, and conflict detection.
//!
//! Lock hierarchy (never invert):
//! 1. `CLOUD_PROCESS_FILE_LOCK` (inter-process file lock, Commit 7)
//! 2. `CLOUD_CONFIG_LOCK` (async mutex over `rclone.conf` and `ludusavi/config.yaml`)
//! 3. `PLAYTIME_GLOBAL_LOCK` (async mutex over `UserPlaytime_<account>.json` and `localconfig.vdf`)
//! 4. `core::game_mutations::acquire` (per-app mutation lock)

use crate::cloud::ludusavi::LudusaviCustomGame;
use crate::cloud::state::{AppCloudState, CloudConflictInfo, CloudSyncState};
use crate::cloud::types::{
    AppSyncPhase, CloudConflictResolution, CloudError, CloudSyncDirection, CloudSyncStatus,
    RemoteAppStatus, SaveMachineMeta, SavePathSource, SmartSyncDecision,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use tokio::sync::Mutex;

/// Async mutex serializing mutations to `rclone.conf` and `ludusavi/config.yaml`.
pub static CLOUD_CONFIG_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Async mutex serializing mutations to `UserPlaytime_<account>.json` and `localconfig.vdf`.
pub static PLAYTIME_GLOBAL_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Artifact inclusion flags controlling guards and sync scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(default)]
    pub saves_synced: bool,
    #[serde(default)]
    pub artifacts_synced: bool,
    #[serde(default)]
    pub save_source: SavePathSource,
}

/// Formats an honest user-facing summary for a completed backup run.
pub fn format_backup_message(
    saves_synced: bool,
    artifacts_synced: bool,
    save_source: SavePathSource,
    artifact_labels: &[&str],
) -> String {
    let artifact_desc = if artifact_labels.is_empty() {
        "Aether data".to_string()
    } else {
        artifact_labels.join(", ")
    };
    match (saves_synced, artifacts_synced) {
        (true, true) => format!("Backed up game saves and {artifact_desc}."),
        (true, false) => "Backed up game saves.".to_string(),
        (false, true) => match save_source {
            SavePathSource::None => {
                format!("Backed up {artifact_desc} (no save paths known for this game).")
            }
            _ => format!("Backed up {artifact_desc} (no local saves found)."),
        },
        (false, false) => "Nothing to back up for this game.".to_string(),
    }
}

/// Formats an honest user-facing summary for a completed restore run.
pub fn format_restore_message(saves_synced: bool, artifacts_synced: bool) -> String {
    match (saves_synced, artifacts_synced) {
        (true, true) => "Restored game saves and Aether data.".to_string(),
        (true, false) => "Restored game saves.".to_string(),
        (false, true) => {
            "Restored Aether data only (no cloud saves found for this game).".to_string()
        }
        (false, false) => "Nothing found on cloud to restore for this game.".to_string(),
    }
}

/// Builds the `customGames` list needed in `ludusavi/config.yaml` during restore
/// when PC A backed up a game via Custom or SteamUfs paths (`AetherApp_<id>`).
///
/// The source paths recorded on PC A are emitted as-is so Ludusavi's `redirects`
/// translate them to PC B's user profile, Steam root, and account ID.
pub fn build_restore_custom_games(
    remote_meta: Option<&SaveMachineMeta>,
) -> Vec<LudusaviCustomGame> {
    let Some(meta) = remote_meta else {
        return Vec::new();
    };
    if meta.custom_save_paths.is_empty() {
        return Vec::new();
    }
    let Some(name) = meta
        .ludusavi_game_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };
    vec![LudusaviCustomGame {
        name: name.to_string(),
        files: meta.custom_save_paths.clone(),
    }]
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

/// Local save snapshot metadata passed into conflict detection.
#[derive(Debug, Clone, Copy)]
pub struct LocalSaveSnapshot<'a> {
    pub sha256: &'a str,
    pub updated_at: u64,
    pub machine_id: &'a str,
    pub machine_name: Option<&'a str>,
    pub file_count: Option<u64>,
    pub total_bytes: Option<u64>,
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
    local: &LocalSaveSnapshot<'_>,
    remote_meta: Option<&SaveMachineMeta>,
) -> Option<CloudConflictInfo> {
    let remote = remote_meta?;
    if remote.content_sha256.is_empty() || remote.content_sha256 == local.sha256 {
        return None;
    }

    let last_synced = local_state.and_then(|s| s.last_synced_sha.as_deref());
    if last_synced == Some(remote.content_sha256.as_str()) {
        return None;
    }

    Some(CloudConflictInfo {
        app_id,
        local_sha256: local.sha256.to_string(),
        local_updated_at: local.updated_at,
        local_machine_id: local.machine_id.to_string(),
        remote_sha256: remote.content_sha256.clone(),
        remote_updated_at: remote.updated_at,
        remote_machine_id: remote.machine_id.clone(),
        local_machine_name: local.machine_name.map(str::to_string),
        local_file_count: local.file_count,
        local_total_bytes: local.total_bytes,
        remote_machine_name: remote.machine_name.clone(),
        remote_file_count: remote.file_count,
        remote_total_bytes: remote.total_bytes,
    })
}

/// Evaluates the 3-way smart sync decision from remote, local, and last-synced
/// content hashes.
///
/// Never silently overwrites differing local saves when `last_synced_sha` is
/// absent or matches neither side; those cases return `SmartSyncDecision::Conflict`.
pub fn decide_smart_sync(
    remote_sha: Option<&str>,
    local_sha: Option<&str>,
    last_synced_sha: Option<&str>,
) -> SmartSyncDecision {
    let remote = remote_sha.map(str::trim).filter(|s| !s.is_empty());
    let local = local_sha.map(str::trim).filter(|s| !s.is_empty());
    let base = last_synced_sha.map(str::trim).filter(|s| !s.is_empty());

    match (remote, local) {
        (None, _) => SmartSyncDecision::Backup,
        (Some(_), None) => SmartSyncDecision::Restore,
        (Some(r), Some(l)) if r == l => SmartSyncDecision::UpToDate,
        (Some(r), Some(_)) if base == Some(r) => SmartSyncDecision::Backup,
        (Some(_), Some(l)) if base == Some(l) => SmartSyncDecision::Restore,
        (Some(_), Some(_)) => SmartSyncDecision::Conflict,
    }
}

/// Local context used by [`classify_remote_status`] to compute a scope-aware
/// sync status without invoking Ludusavi.
#[derive(Debug, Clone, Copy)]
pub struct RemoteStatusContext<'a> {
    pub scope: SyncScopeFlags,
    pub has_local_save_backup: bool,
    pub has_local_lua: bool,
    pub local_aether_sha: Option<&'a str>,
}

/// Classifies an app's cloud sync status from remote metadata, local sync
/// state, active sync scope, and local save/artifact fingerprints without
/// running Ludusavi.
pub fn classify_remote_status(
    app_id: u32,
    local_state: Option<&AppCloudState>,
    remote_meta: Option<&SaveMachineMeta>,
    ctx: RemoteStatusContext<'_>,
) -> RemoteAppStatus {
    let valid_remote_saves = remote_meta.filter(|m| !m.content_sha256.trim().is_empty());
    let remote_aether_sha = remote_meta
        .and_then(|m| m.aether_sha256.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_remote_artifacts =
        remote_aether_sha.is_some() || remote_meta.is_some_and(|m| m.has_aether_artifacts);
    let active_remote = remote_meta.filter(|m| {
        !m.content_sha256.trim().is_empty()
            || m.has_aether_artifacts
            || m.aether_sha256
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    });

    let has_conflict = local_state
        .and_then(|s| s.pending_conflict.as_ref())
        .is_some();
    let last_synced_save = local_state
        .and_then(|s| s.last_synced_sha.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let last_synced_aether = local_state
        .and_then(|s| s.last_synced_aether_sha.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let last_synced_at = local_state.and_then(|s| s.last_synced_at);
    let local_aether_sha = ctx
        .local_aether_sha
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut cloud_newer = false;
    let mut local_newer = false;

    if ctx.scope.include_saves {
        if let Some(remote) = valid_remote_saves {
            if last_synced_save != Some(remote.content_sha256.as_str()) {
                cloud_newer = true;
            }
        } else if ctx.has_local_save_backup {
            local_newer = true;
        }
    }

    let artifacts_enabled = ctx.scope.include_lua_manifests || ctx.scope.include_achievements;
    if artifacts_enabled {
        match (remote_aether_sha, local_aether_sha) {
            (Some(r), Some(l)) if r == l => {}
            (Some(r), Some(_)) if last_synced_aether == Some(r) => {
                local_newer = true;
            }
            (Some(_), Some(l)) if last_synced_aether == Some(l) => {
                cloud_newer = true;
            }
            (Some(_), Some(_)) => {
                let remote_ts = active_remote.map(|m| m.updated_at).unwrap_or(0);
                if remote_ts > last_synced_at.unwrap_or(0) {
                    cloud_newer = true;
                } else {
                    local_newer = true;
                }
            }
            (Some(_), None) => {
                cloud_newer = true;
            }
            (None, local_sha) => {
                if has_remote_artifacts {
                    let remote_ts = active_remote.map(|m| m.updated_at).unwrap_or(0);
                    if !ctx.has_local_lua || last_synced_at.is_none_or(|ts| ts < remote_ts) {
                        cloud_newer = true;
                    }
                } else if local_sha.is_some() && last_synced_at.is_none() {
                    local_newer = true;
                }
            }
        }
    }

    let status = if has_conflict {
        CloudSyncStatus::Conflict
    } else if cloud_newer {
        CloudSyncStatus::CloudNewer
    } else if local_newer {
        CloudSyncStatus::LocalOnly
    } else if active_remote.is_some()
        || last_synced_at.is_some()
        || (!ctx.scope.include_saves && !artifacts_enabled)
    {
        CloudSyncStatus::UpToDate
    } else {
        CloudSyncStatus::LocalOnly
    };

    let remote_game_name = active_remote.and_then(|m| {
        m.game_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                m.ludusavi_game_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty() && !s.starts_with("AetherApp_"))
            })
            .map(str::to_string)
    });

    RemoteAppStatus {
        app_id,
        status,
        remote_updated_at: active_remote.map(|m| m.updated_at),
        remote_machine_name: active_remote.and_then(|m| m.machine_name.clone()),
        remote_machine_id: active_remote.map(|m| m.machine_id.clone()),
        remote_file_count: valid_remote_saves.and_then(|m| m.file_count),
        remote_total_bytes: valid_remote_saves.and_then(|m| m.total_bytes),
        remote_sha256: valid_remote_saves.map(|m| m.content_sha256.clone()),
        remote_game_name,
        has_remote_artifacts,
        remote_aether_sha256: remote_aether_sha.map(str::to_string),
    }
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

/// Persists the last synced Aether artifact hash for `app_id`.
pub fn record_aether_sha_checkpoint(
    state: &mut CloudSyncState,
    app_id: u32,
    aether_sha: Option<String>,
) {
    let Some(sha) = aether_sha.filter(|s| !s.trim().is_empty()) else {
        return;
    };
    let entry = state.apps.entry(app_id).or_insert_with(|| AppCloudState {
        app_id,
        ..Default::default()
    });
    entry.last_synced_aether_sha = Some(sha);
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

/// Persists the discovered save path source for `app_id` without modifying sync checkpoints.
pub fn record_save_source(state: &mut CloudSyncState, app_id: u32, source: SavePathSource) {
    let entry = state.apps.entry(app_id).or_insert_with(|| AppCloudState {
        app_id,
        ..Default::default()
    });
    entry.save_source = Some(source);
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

/// Computes a deterministic SHA-256 digest, total file count, and total byte
/// size over all files inside `dir` (sorted by relative path) in a single pass.
pub fn summarize_directory_contents(dir: &Path) -> Result<(String, u64, u64), CloudError> {
    let mut files = Vec::new();
    collect_files_sorted(dir, dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut file_count = 0u64;
    let mut total_bytes = 0u64;
    for (rel, full_path) in files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        let bytes = fs::read(&full_path)
            .map_err(|e| CloudError::Io(format!("read {}: {e}", full_path.display())))?;
        file_count += 1;
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        hasher.update(bytes.len().to_le_bytes());
        hasher.update(&bytes);
    }
    Ok((format!("{:x}", hasher.finalize()), file_count, total_bytes))
}

/// Computes a deterministic SHA-256 digest over all files inside `dir`
/// (sorted by relative path).
pub fn hash_directory_contents(dir: &Path) -> Result<String, CloudError> {
    summarize_directory_contents(dir).map(|(sha, _, _)| sha)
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
            machine_name: Some("LAPTOP-B".to_string()),
            file_count: Some(5),
            total_bytes: Some(4096),
            game_name: Some("Portal 2".to_string()),
            has_aether_artifacts: true,
            aether_sha256: None,
        };

        // PC A modifies locally (sha3) and tries to push -> Conflict!
        let local_snap = LocalSaveSnapshot {
            sha256: "sha3",
            updated_at: 2500,
            machine_id: &pc_a.machine_id,
            machine_name: Some("DESKTOP-A"),
            file_count: Some(3),
            total_bytes: Some(2048),
        };
        let conflict =
            detect_save_conflict(620, pc_a.apps.get(&620), &local_snap, Some(&remote_from_b))
                .expect("divergence must produce conflict");
        assert_eq!(conflict.local_sha256, "sha3");
        assert_eq!(conflict.remote_sha256, "sha2");
        assert_eq!(conflict.remote_machine_id, "pc-b");
        assert_eq!(conflict.local_machine_name.as_deref(), Some("DESKTOP-A"));
        assert_eq!(conflict.local_file_count, Some(3));
        assert_eq!(conflict.local_total_bytes, Some(2048));
        assert_eq!(conflict.remote_machine_name.as_deref(), Some("LAPTOP-B"));
        assert_eq!(conflict.remote_file_count, Some(5));
        assert_eq!(conflict.remote_total_bytes, Some(4096));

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

    #[test]
    fn format_messages_cover_all_saves_and_artifacts_combinations() {
        assert_eq!(
            format_backup_message(true, true, SavePathSource::SteamUfs, &[]),
            "Backed up game saves and Aether data."
        );
        assert_eq!(
            format_backup_message(true, false, SavePathSource::Custom, &[]),
            "Backed up game saves."
        );
        assert_eq!(
            format_backup_message(false, true, SavePathSource::None, &["Lua/manifests"]),
            "Backed up Lua/manifests (no save paths known for this game)."
        );
        assert_eq!(
            format_backup_message(
                false,
                true,
                SavePathSource::Ludusavi,
                &["Lua/manifests", "achievements"]
            ),
            "Backed up Lua/manifests, achievements (no local saves found)."
        );
        assert_eq!(
            format_backup_message(false, false, SavePathSource::None, &[]),
            "Nothing to back up for this game."
        );

        assert_eq!(
            format_restore_message(true, true),
            "Restored game saves and Aether data."
        );
        assert_eq!(format_restore_message(true, false), "Restored game saves.");
        assert_eq!(
            format_restore_message(false, true),
            "Restored Aether data only (no cloud saves found for this game)."
        );
        assert_eq!(
            format_restore_message(false, false),
            "Nothing found on cloud to restore for this game."
        );
    }

    #[test]
    fn build_restore_custom_games_emits_pc_a_paths_for_multi_pc_redirect_restore() {
        use crate::cloud::redirects::build_redirects;
        use crate::cloud::types::LocalMachineContext;

        let remote_meta = SaveMachineMeta {
            app_id: 3618390,
            ludusavi_game_name: Some("AetherApp_3618390".to_string()),
            source_user_profile: r"C:\Users\Roberto".to_string(),
            source_steam_root: r"C:\Program Files (x86)\Steam".to_string(),
            source_account_id: Some("111".to_string()),
            updated_at: 1_700_000_000,
            content_sha256: "abc".to_string(),
            machine_id: "pc-a".to_string(),
            save_source: SavePathSource::SteamUfs,
            custom_save_paths: vec![
                "C:/Users/Roberto/AppData/LocalLow/Studio/Gamblers Table".to_string()
            ],
            machine_name: None,
            file_count: None,
            total_bytes: None,
            game_name: None,
            has_aether_artifacts: false,
            aether_sha256: None,
        };

        let custom_games = build_restore_custom_games(Some(&remote_meta));
        assert_eq!(custom_games.len(), 1);
        assert_eq!(custom_games[0].name, "AetherApp_3618390");
        assert_eq!(
            custom_games[0].files,
            vec!["C:/Users/Roberto/AppData/LocalLow/Studio/Gamblers Table"]
        );

        let redirects = build_redirects(
            &remote_meta,
            &LocalMachineContext {
                user_profile: r"C:\Users\OtherUser".to_string(),
                steam_root: r"D:\Steam".to_string(),
                account_id: Some("222".to_string()),
            },
        );
        assert!(redirects
            .iter()
            .any(|r| r.source == "C:/Users/Roberto" && r.target == "C:/Users/OtherUser"));

        // PCGamingWiki manifest-backed games have empty custom_save_paths -> no customGames.
        let mut manifest_meta = remote_meta;
        manifest_meta.custom_save_paths.clear();
        assert!(build_restore_custom_games(Some(&manifest_meta)).is_empty());
        assert!(build_restore_custom_games(None).is_empty());
    }

    #[test]
    fn summarize_directory_contents_returns_exact_sha_count_and_bytes() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("slot1")).unwrap();
        fs::write(tmp.path().join("slot1").join("a.sav"), b"hello").unwrap();
        fs::write(tmp.path().join("b.sav"), b"world!").unwrap();

        let (sha, file_count, total_bytes) = summarize_directory_contents(tmp.path()).unwrap();
        assert_eq!(file_count, 2);
        assert_eq!(total_bytes, 11);
        assert_eq!(sha, hash_directory_contents(tmp.path()).unwrap());
    }

    #[test]
    fn decide_smart_sync_covers_all_three_way_cases() {
        // 1. No remote, local present -> Backup
        assert_eq!(
            decide_smart_sync(None, Some("sha-local"), None),
            SmartSyncDecision::Backup
        );
        // 2. No remote, no local -> Backup (artifacts only / no saves)
        assert_eq!(
            decide_smart_sync(None, None, None),
            SmartSyncDecision::Backup
        );
        // 3. Remote exists, no local -> Restore (fresh PC pull)
        assert_eq!(
            decide_smart_sync(Some("sha-remote"), None, None),
            SmartSyncDecision::Restore
        );
        // 4. Remote == Local -> UpToDate
        assert_eq!(
            decide_smart_sync(Some("sha-same"), Some("sha-same"), None),
            SmartSyncDecision::UpToDate
        );
        // 5. Remote != Local, last_synced == remote -> Backup (local fast-forward)
        assert_eq!(
            decide_smart_sync(Some("sha-old"), Some("sha-new"), Some("sha-old")),
            SmartSyncDecision::Backup
        );
        // 6. Remote != Local, last_synced == local -> Restore (remote fast-forward)
        assert_eq!(
            decide_smart_sync(Some("sha-new"), Some("sha-old"), Some("sha-old")),
            SmartSyncDecision::Restore
        );
        // 7a. Remote != Local, last_synced == None -> Conflict (never silently overwrite)
        assert_eq!(
            decide_smart_sync(Some("sha-remote"), Some("sha-local"), None),
            SmartSyncDecision::Conflict
        );
        // 7b. Remote != Local, last_synced == older base -> Conflict (3-way divergence)
        assert_eq!(
            decide_smart_sync(Some("sha-remote"), Some("sha-local"), Some("sha-base")),
            SmartSyncDecision::Conflict
        );
    }

    #[test]
    fn classify_remote_status_maps_conflict_cloud_newer_up_to_date_and_local_only() {
        let remote = SaveMachineMeta {
            app_id: 620,
            ludusavi_game_name: Some("Portal 2".to_string()),
            source_user_profile: "C:/Users/A".to_string(),
            source_steam_root: "C:/Steam".to_string(),
            source_account_id: None,
            updated_at: 2000,
            content_sha256: "sha-remote".to_string(),
            machine_id: "pc-a".to_string(),
            save_source: SavePathSource::Ludusavi,
            custom_save_paths: Vec::new(),
            machine_name: Some("DESKTOP-A".to_string()),
            file_count: Some(4),
            total_bytes: Some(9216),
            game_name: Some("Portal 2".to_string()),
            has_aether_artifacts: true,
            aether_sha256: None,
        };

        let all_scope = SyncScopeFlags::default();

        // No remote and never synced -> LocalOnly
        let local_only = classify_remote_status(
            620,
            None,
            None,
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: false,
                has_local_lua: true,
                local_aether_sha: Some("art-v1"),
            },
        );
        assert_eq!(local_only.status, CloudSyncStatus::LocalOnly);
        assert_eq!(local_only.remote_updated_at, None);

        // No remote saves, artifacts already synced, no local save backup -> UpToDate
        let artifact_only_state = AppCloudState {
            app_id: 620,
            last_synced_at: Some(1500),
            ..Default::default()
        };
        let artifact_synced = classify_remote_status(
            620,
            Some(&artifact_only_state),
            None,
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: false,
                has_local_lua: true,
                local_aether_sha: None,
            },
        );
        assert_eq!(artifact_synced.status, CloudSyncStatus::UpToDate);

        // No remote saves, but an un-uploaded local save backup exists -> LocalOnly
        let pending_upload = classify_remote_status(
            620,
            Some(&artifact_only_state),
            None,
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: true,
                has_local_lua: true,
                local_aether_sha: None,
            },
        );
        assert_eq!(pending_upload.status, CloudSyncStatus::LocalOnly);

        // Remote exists, no local checkpoint -> CloudNewer
        let newer = classify_remote_status(
            620,
            None,
            Some(&remote),
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: false,
                has_local_lua: false,
                local_aether_sha: None,
            },
        );
        assert_eq!(newer.status, CloudSyncStatus::CloudNewer);
        assert_eq!(newer.remote_machine_name.as_deref(), Some("DESKTOP-A"));
        assert_eq!(newer.remote_game_name.as_deref(), Some("Portal 2"));
        assert!(newer.has_remote_artifacts);
        assert_eq!(newer.remote_file_count, Some(4));
        assert_eq!(newer.remote_total_bytes, Some(9216));

        // Remote exists and matches last_synced_sha with local lua -> UpToDate
        let synced_state = AppCloudState {
            app_id: 620,
            last_synced_sha: Some("sha-remote".to_string()),
            last_synced_at: Some(2000),
            ..Default::default()
        };
        let up_to_date = classify_remote_status(
            620,
            Some(&synced_state),
            Some(&remote),
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: true,
                has_local_lua: true,
                local_aether_sha: None,
            },
        );
        assert_eq!(up_to_date.status, CloudSyncStatus::UpToDate);

        // Remote artifact-only entry (with aether_sha256) on a clean second PC -> CloudNewer
        let remote_artifact_only = SaveMachineMeta {
            content_sha256: String::new(),
            file_count: None,
            total_bytes: None,
            has_aether_artifacts: true,
            aether_sha256: Some("art-v1".to_string()),
            ..remote.clone()
        };
        let cloud_only_lua = classify_remote_status(
            620,
            None,
            Some(&remote_artifact_only),
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: false,
                has_local_lua: false,
                local_aether_sha: None,
            },
        );
        assert_eq!(cloud_only_lua.status, CloudSyncStatus::CloudNewer);
        assert_eq!(cloud_only_lua.remote_game_name.as_deref(), Some("Portal 2"));
        assert!(cloud_only_lua.has_remote_artifacts);

        // Same artifact-only entry on PC 1 with matching local hash -> UpToDate
        let synced_artifact_state = AppCloudState {
            app_id: 620,
            last_synced_at: Some(2000),
            last_synced_aether_sha: Some("art-v1".to_string()),
            ..Default::default()
        };
        let synced_lua = classify_remote_status(
            620,
            Some(&synced_artifact_state),
            Some(&remote_artifact_only),
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: false,
                has_local_lua: true,
                local_aether_sha: Some("art-v1"),
            },
        );
        assert_eq!(synced_lua.status, CloudSyncStatus::UpToDate);

        // Over time, local .lua or achievements change (art-v2 != art-v1) -> LocalOnly (needs upload)
        let drifted_local = classify_remote_status(
            620,
            Some(&synced_artifact_state),
            Some(&remote_artifact_only),
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: false,
                has_local_lua: true,
                local_aether_sha: Some("art-v2"),
            },
        );
        assert_eq!(drifted_local.status, CloudSyncStatus::LocalOnly);

        // Scope-aware: if user disabled saves and only Lua/achievements are enabled,
        // matching artifacts are UpToDate even when remote saves differ.
        let artifacts_only_scope = SyncScopeFlags {
            include_saves: false,
            include_achievements: true,
            include_playtime: false,
            include_lua_manifests: true,
        };
        let remote_with_art = SaveMachineMeta {
            aether_sha256: Some("art-v1".to_string()),
            ..remote.clone()
        };
        let scoped_up_to_date = classify_remote_status(
            620,
            Some(&synced_artifact_state),
            Some(&remote_with_art),
            RemoteStatusContext {
                scope: artifacts_only_scope,
                has_local_save_backup: false,
                has_local_lua: true,
                local_aether_sha: Some("art-v1"),
            },
        );
        assert_eq!(scoped_up_to_date.status, CloudSyncStatus::UpToDate);

        // Pending conflict takes precedence -> Conflict
        let conflict_state = AppCloudState {
            app_id: 620,
            last_synced_sha: Some("sha-remote".to_string()),
            pending_conflict: Some(CloudConflictInfo {
                app_id: 620,
                local_sha256: "l".to_string(),
                local_updated_at: 1,
                local_machine_id: "pc-b".to_string(),
                remote_sha256: "r".to_string(),
                remote_updated_at: 2,
                remote_machine_id: "pc-a".to_string(),
                local_machine_name: None,
                local_file_count: None,
                local_total_bytes: None,
                remote_machine_name: None,
                remote_file_count: None,
                remote_total_bytes: None,
            }),
            ..Default::default()
        };
        let conflict = classify_remote_status(
            620,
            Some(&conflict_state),
            Some(&remote),
            RemoteStatusContext {
                scope: all_scope,
                has_local_save_backup: true,
                has_local_lua: true,
                local_aether_sha: None,
            },
        );
        assert_eq!(conflict.status, CloudSyncStatus::Conflict);
    }
}
