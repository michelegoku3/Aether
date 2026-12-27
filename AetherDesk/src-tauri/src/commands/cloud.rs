//! Tauri IPC commands for Cloud Saves.
//!
//! All argument keys are derived by Tauri as `lowerCamelCase` from Rust param
//! names, and the Steam path is always resolved in the backend (§7 & §8).

use crate::cloud::archive::BackupArchiveReport;
pub use crate::cloud::catalog::BackupGameEntry;
use crate::cloud::engine::{SyncRunResult, SyncScopeFlags};
use crate::cloud::rclone::CloudProviderConfig;
use crate::cloud::safety::SafetyBackupInfo;
pub use crate::cloud::service::CloudStatusSnapshot;
use crate::cloud::types::{CloudConflictResolution, RemoteAppStatus};
use crate::util::dialog::file_path_to_string;
use std::path::PathBuf;
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub fn cloud_get_status(app: tauri::AppHandle) -> Result<CloudStatusSnapshot, String> {
    crate::cloud::service::get_status(&app)
}

#[tauri::command]
pub async fn cloud_configure_provider(
    app: tauri::AppHandle,
    config: CloudProviderConfig,
    remote_name: Option<String>,
    remote_path: Option<String>,
) -> Result<CloudStatusSnapshot, String> {
    crate::cloud::service::configure_provider(app, config, remote_name, remote_path).await
}

#[tauri::command]
pub fn cloud_cancel_auth() -> Result<bool, String> {
    Ok(crate::cloud::service::cancel_auth())
}

#[tauri::command]
pub fn cloud_cancel_sync() -> Result<bool, String> {
    Ok(crate::cloud::service::cancel_sync())
}

#[tauri::command]
pub async fn cloud_test_connection(app: tauri::AppHandle) -> Result<bool, String> {
    crate::cloud::service::test_connection(app).await
}

/// Disconnects the active cloud provider without deleting local backups under
/// `<AetherData>/backup`, returning the updated `CloudStatusSnapshot`.
#[tauri::command]
pub async fn cloud_disconnect_provider(
    app: tauri::AppHandle,
) -> Result<CloudStatusSnapshot, String> {
    crate::cloud::service::disconnect_provider(app).await
}

/// Ensures `<AetherData>/backup` exists and opens it in Windows Explorer.
#[tauri::command]
pub fn cloud_open_backup_root() -> Result<(), String> {
    crate::cloud::service::open_backup_root()
}

/// Prompts the user for a destination `.zip` path and exports `<AetherData>/backup`.
#[tauri::command]
pub async fn cloud_export_backup_archive(
    app: tauri::AppHandle,
) -> Result<Option<BackupArchiveReport>, String> {
    let start_dir = dirs::home_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let app_for_dialog = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app_for_dialog
            .dialog()
            .file()
            .set_title("Export Aether Backup")
            .set_directory(&start_dir)
            .set_file_name("aether-backup.zip")
            .add_filter("ZIP archive", &["zip"])
            .blocking_save_file()
    })
    .await
    .map_err(|e| format!("Backup export dialog task failed: {e}"))?;

    let Some(file_path) = picked else {
        return Ok(None);
    };
    let Some(dst_str) = file_path_to_string(file_path)? else {
        return Ok(None);
    };
    let report = crate::cloud::service::export_backup_archive(PathBuf::from(dst_str)).await?;
    Ok(Some(report))
}

/// Prompts the user for an exported backup `.zip` archive and safely merges it
/// into `<AetherData>/backup`, preserving existing `latest.zip` snapshots first.
#[tauri::command]
pub async fn cloud_import_backup_archive(
    app: tauri::AppHandle,
) -> Result<Option<BackupArchiveReport>, String> {
    let start_dir = dirs::home_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let app_for_dialog = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app_for_dialog
            .dialog()
            .file()
            .set_title("Import Aether Backup")
            .set_directory(&start_dir)
            .add_filter("ZIP archive", &["zip"])
            .blocking_pick_file()
    })
    .await
    .map_err(|e| format!("Backup import dialog task failed: {e}"))?;

    let Some(file_path) = picked else {
        return Ok(None);
    };
    let Some(src_str) = file_path_to_string(file_path)? else {
        return Ok(None);
    };
    let report = crate::cloud::service::import_backup_archive(&app, PathBuf::from(src_str)).await?;
    Ok(Some(report))
}

#[tauri::command]
pub async fn cloud_backup_game(
    app: tauri::AppHandle,
    app_id: u32,
    scope_override: Option<SyncScopeFlags>,
) -> Result<SyncRunResult, String> {
    crate::cloud::service::backup_game(app, app_id, scope_override).await
}

#[tauri::command]
pub async fn cloud_restore_game(
    app: tauri::AppHandle,
    app_id: u32,
    allow_steam_kill: bool,
    conflict_resolution: Option<CloudConflictResolution>,
    scope_override: Option<SyncScopeFlags>,
) -> Result<SyncRunResult, String> {
    crate::cloud::service::restore_game(
        app,
        app_id,
        allow_steam_kill,
        conflict_resolution,
        scope_override,
    )
    .await
}

#[tauri::command]
pub async fn cloud_sync_all(app: tauri::AppHandle) -> Result<Vec<SyncRunResult>, String> {
    crate::cloud::service::sync_all(app).await
}

/// Fetches remote save metadata in a single `rclone copy` call and classifies
/// each known game against local sync checkpoints without running Ludusavi or
/// acquiring `cloud_sync.lock`.
#[tauri::command]
pub async fn cloud_fetch_remote_status(
    app: tauri::AppHandle,
) -> Result<Vec<RemoteAppStatus>, String> {
    crate::cloud::service::fetch_remote_status(app).await
}

/// Performs a 3-way smart sync for `app_id`: backs up when local fast-forwards,
/// restores when remote fast-forwards, reports `Synced` when identical, and
/// pauses with `Conflict` when both sides diverged.
#[tauri::command]
pub async fn cloud_smart_sync_game(
    app: tauri::AppHandle,
    app_id: u32,
    allow_steam_kill: bool,
    scope_override: Option<SyncScopeFlags>,
) -> Result<SyncRunResult, String> {
    crate::cloud::service::smart_sync_game(app, app_id, allow_steam_kill, scope_override).await
}

/// Lists all managed games with their resolved save source, sync checkpoint, and
/// local artifact status for the Backup view.
#[tauri::command]
pub async fn cloud_list_backup_games(
    app: tauri::AppHandle,
) -> Result<Vec<BackupGameEntry>, String> {
    crate::cloud::service::list_backup_games(app).await
}

/// Marks a game as excluded from (or re-included in) automatic and batch backups.
/// When `excluded` and `delete_backup` are both true, removes the game's local
/// save backup directory and deletes its remote `saves.zip` + `index.json` entry.
#[tauri::command]
pub async fn cloud_set_game_excluded(
    app: tauri::AppHandle,
    app_id: u32,
    excluded: bool,
    delete_backup: bool,
) -> Result<(), String> {
    crate::cloud::service::set_game_excluded(app, app_id, excluded, delete_backup).await
}

/// Sets or clears manual custom save folder overrides for a specific Steam AppID.
#[tauri::command]
pub async fn cloud_set_custom_save_paths(
    app_id: u32,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    crate::cloud::service::set_custom_save_paths(app_id, paths).await
}

/// Opens the native folder picker for selecting a custom game save folder.
#[tauri::command]
pub async fn cloud_pick_save_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let start_dir = dirs::home_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("Select game save folder")
            .set_directory(&start_dir)
            .blocking_pick_folder()
    })
    .await
    .map_err(|e| format!("Save folder dialog task failed: {e}"))?;

    match picked {
        Some(file_path) => file_path_to_string(file_path),
        None => Ok(None),
    }
}

/// Opens the resolved local save folder for `app_id` in the OS file manager.
#[tauri::command]
pub async fn cloud_open_save_folder(app: tauri::AppHandle, app_id: u32) -> Result<(), String> {
    crate::cloud::service::open_save_folder(app, app_id).await
}

#[tauri::command]
pub fn cloud_list_safety_backups(app_id: u32) -> Result<Vec<SafetyBackupInfo>, String> {
    crate::cloud::service::list_safety_backups(app_id)
}

#[tauri::command]
pub async fn cloud_restore_safety_backup(
    app: tauri::AppHandle,
    app_id: u32,
    snapshot_id: String,
    allow_steam_kill: bool,
) -> Result<(), String> {
    crate::cloud::service::restore_safety_backup(app, app_id, snapshot_id, allow_steam_kill).await
}
