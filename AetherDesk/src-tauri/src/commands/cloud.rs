//! Tauri IPC commands for Cloud Saves.
//!
//! All argument keys are derived by Tauri as `lowerCamelCase` from Rust param
//! names, and the Steam path is always resolved in the backend (§7 & §8).

use crate::achievements::store::default_steam_gate;
use crate::cloud::archive::{
    commit_shared_remote_index_entry, export_backup_root_to_zip, fetch_remote_index,
    import_backup_archive_into_root, pack_dir_to_zip, read_local_save_info,
    remove_remote_index_entry, unpack_zip_to_dir, upsert_remote_index_entry,
    write_local_save_backup, BackupArchiveReport, RemoteCloudIndex, LOCAL_SAVES_ARCHIVE_NAME,
    LOCAL_SAVES_META_NAME,
};
use crate::cloud::artifacts::{
    collect_app_artifacts_with_steam, describe_collected_artifacts, hash_collected_artifacts,
    restore_achievements_monotone, restore_lua_and_manifests, restore_playtime_monotone,
    stage_collected_artifacts, ArtifactSyncOptions,
};
use crate::cloud::engine::{
    build_restore_custom_games, classify_remote_status, decide_smart_sync, detect_save_conflict,
    dir_has_files, evaluate_sync_guards, format_backup_message, format_restore_message,
    hash_directory_contents, plan_conflict_resolution, record_aether_sha_checkpoint,
    record_artifact_sync_checkpoint, record_pending_conflict, record_save_source,
    record_sync_checkpoint, summarize_directory_contents, LocalSaveSnapshot, RemoteStatusContext,
    SyncRunResult, SyncScopeFlags, CLOUD_CONFIG_LOCK, PLAYTIME_GLOBAL_LOCK,
};
use crate::cloud::lock::CloudProcessLock;
use crate::cloud::ludusavi::{
    ludusavi_restore_succeeded, summarize_game_entry, write_config_yaml, LudusaviAdapter,
    LudusaviBackupFormat, LudusaviConfig, LudusaviCustomGame,
};
use crate::cloud::rclone::{
    cancel_active_oauth, remote_spec, sanitize_rclone_output, CloudProviderConfig, RcloneAdapter,
};
use crate::cloud::redirects::build_redirects;
use crate::cloud::runner::{
    cancel_active_sync_process, is_sync_cancelled, reset_sync_cancel, SystemProcessRunner,
};
use crate::cloud::safety::{
    create_safety_snapshot_with_retention, list_safety_snapshots, restore_safety_snapshot_files,
    SafetyBackupInfo, SafetySnapshotSources,
};
use crate::cloud::save_paths::{
    is_synthetic_custom_game_name, normalize_custom_paths, resolve_save_target_fast,
    resolve_save_target_with_finder, WindowsPathEnv,
};
use crate::cloud::state::{
    current_machine_name, load_or_init_state, save_state, AppCloudState, CloudConflictInfo,
};
use crate::cloud::types::{
    AppSyncPhase, BatchStage, CloudConflictResolution, CloudError, CloudSyncBatchProgress,
    CloudSyncDirection, CloudTransferProgress, LocalMachineContext, RemoteAppStatus,
    SaveMachineMeta, SavePathSource, SmartSyncDecision,
};
use crate::commands::command_steam_path;
use crate::core::paths::LocalAppPaths;
use crate::core::settings::SettingsManager;
use crate::core::state_io::write_atomic;
use crate::core::steam_process::is_steam_running_fresh as is_steam_running;
use crate::external_tools::catalog::{
    inspect_status, ExternalToolId, ExternalToolState, ExternalToolStatus,
};
use crate::steam::appinfo::{read_app_ufs_config, read_apps_ufs_configs};
use crate::steam::library::{SteamInstallEntry, SteamLibraryScanner};
use crate::util::dialog::file_path_to_string;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::Emitter;
use tauri_plugin_dialog::DialogExt;

pub const CLOUD_TRANSFER_PROGRESS_EVENT: &str = "cloud-transfer-progress";
pub const CLOUD_SYNC_BATCH_PROGRESS_EVENT: &str = "cloud-sync-batch-progress";
const PROCESS_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

static ACTIVE_BATCH_PROGRESS: LazyLock<Mutex<Option<CloudSyncBatchProgress>>> =
    LazyLock::new(|| Mutex::new(None));

/// High-level readiness state of the Cloud Saves subsystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSetupState {
    ToolsMissing,
    ToolsCorrupted,
    ProviderUnconfigured,
    Ready,
}

/// Complete status snapshot returned to Settings and Library views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudStatusSnapshot {
    pub setup_state: CloudSetupState,
    pub enabled: bool,
    pub auto_sync_on_exit: bool,
    pub provider: String,
    pub remote_name: String,
    pub remote_path: String,
    pub machine_id: String,
    pub ludusavi: ExternalToolStatus,
    pub rclone: ExternalToolStatus,
    pub apps: Vec<AppCloudState>,
    pub active_batch: Option<CloudSyncBatchProgress>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn compute_setup_state(
    ludusavi: &ExternalToolStatus,
    rclone: &ExternalToolStatus,
    provider: &str,
) -> CloudSetupState {
    if ludusavi.state == ExternalToolState::Corrupted
        || rclone.state == ExternalToolState::Corrupted
    {
        return CloudSetupState::ToolsCorrupted;
    }
    if ludusavi.state != ExternalToolState::Ready || rclone.state != ExternalToolState::Ready {
        return CloudSetupState::ToolsMissing;
    }
    if provider.trim().is_empty() {
        return CloudSetupState::ProviderUnconfigured;
    }
    CloudSetupState::Ready
}

fn build_status_snapshot(app: &tauri::AppHandle) -> Result<CloudStatusSnapshot, String> {
    let settings = SettingsManager::new(app).load();
    let ludusavi = inspect_status(ExternalToolId::Ludusavi);
    let rclone = inspect_status(ExternalToolId::Rclone);
    let setup_state = compute_setup_state(&ludusavi, &rclone, &settings.cloud_provider);

    let state = load_or_init_state(&LocalAppPaths::state_dir()).map_err(String::from)?;
    let apps = state.apps.into_values().collect();
    let active_batch = ACTIVE_BATCH_PROGRESS
        .lock()
        .ok()
        .and_then(|guard| guard.clone());

    Ok(CloudStatusSnapshot {
        setup_state,
        enabled: settings.cloud_saves_enabled,
        auto_sync_on_exit: settings.cloud_auto_sync_on_exit,
        provider: settings.cloud_provider,
        remote_name: settings.cloud_remote_name,
        remote_path: settings.cloud_remote_path,
        machine_id: state.machine_id,
        ludusavi,
        rclone,
        apps,
        active_batch,
    })
}

fn require_tool_ready(id: ExternalToolId) -> Result<PathBuf, CloudError> {
    let status = inspect_status(id);
    if status.state != ExternalToolState::Ready {
        return Err(CloudError::ToolUnavailable {
            tool: id.as_str().to_string(),
            detail: format!(
                "{} is {:?}. Install or repair it first.",
                status.display_name, status.state
            ),
        });
    }
    let dir = match id {
        ExternalToolId::Ludusavi => LocalAppPaths::ludusavi_dir().join("ludusavi.exe"),
        ExternalToolId::Rclone => LocalAppPaths::rclone_dir().join("rclone.exe"),
        ExternalToolId::Steamless => LocalAppPaths::steamless_dir().join("Steamless.CLI.exe"),
        ExternalToolId::Uco2 => LocalAppPaths::uco2_dir(),
    };
    Ok(dir)
}

fn resolve_active_account_id(steam_root: &Path) -> Option<u32> {
    let steam64_str = crate::steam::loginusers::detect_active_steam_id(steam_root)
        .map(|(id, _)| id)
        .or_else(|| {
            crate::steam::loginusers::read_accounts(steam_root)
                .into_iter()
                .next()
                .map(|a| a.steam_id)
        })?;
    let steam64 = steam64_str.parse::<u64>().ok()?;
    let id = steam64.checked_sub(76_561_197_960_265_728)?;
    u32::try_from(id).ok().filter(|&v| v != 0)
}

fn emit_progress(app: &tauri::AppHandle, progress: CloudTransferProgress) {
    let _ = app.emit(CLOUD_TRANSFER_PROGRESS_EVENT, progress);
}

/// Acquires the per-game cloud sync locks in the canonical order
/// (`CLOUD_CONFIG_LOCK` -> `PLAYTIME_GLOBAL_LOCK` -> `CloudProcessLock` ->
/// `game_mutations`) and resets the cooperative cancel flag. Releases all locks
/// in reverse order on drop.
struct CloudSyncLockGuard {
    app_id: u32,
    op: &'static str,
    _game_guard: crate::core::game_mutations::MutationGuard,
    _proc_lock: CloudProcessLock,
    _pt_guard: tokio::sync::MutexGuard<'static, ()>,
    _cfg_guard: tokio::sync::MutexGuard<'static, ()>,
}

impl Drop for CloudSyncLockGuard {
    fn drop(&mut self) {
        crate::desk_log_info!(
            "cloud",
            "sm=cloud_sync event=locks_released op={} app_id={}",
            self.op,
            self.app_id
        );
    }
}

async fn acquire_cloud_sync_locks(
    steam_root: &Path,
    app_id: u32,
    op: &'static str,
) -> Result<CloudSyncLockGuard, String> {
    let cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let proc_lock = tauri::async_runtime::spawn_blocking(move || {
        CloudProcessLock::acquire_with_timeout(&LocalAppPaths::state_dir(), PROCESS_LOCK_TIMEOUT)
    })
    .await
    .map_err(|e| format!("Failed to acquire cloud process lock: {e}"))?
    .map_err(|e| sanitize_rclone_output(&e.to_string()))?;
    let game_guard = crate::core::game_mutations::acquire(steam_root, app_id, op)
        .await
        .map_err(|e| format!("Game {app_id} is busy: {e}"))?;
    reset_sync_cancel();
    crate::desk_log_info!(
        "cloud",
        "sm=cloud_sync event=locks_acquired op={} app_id={}",
        op,
        app_id
    );
    Ok(CloudSyncLockGuard {
        app_id,
        op,
        _game_guard: game_guard,
        _proc_lock: proc_lock,
        _pt_guard: pt_guard,
        _cfg_guard: cfg_guard,
    })
}

fn emit_batch_progress(app: &tauri::AppHandle, progress: CloudSyncBatchProgress) {
    crate::desk_log_info!(
        "cloud",
        "sm=cloud_batch event=stage stage={} active={} completed={}/{} app_id={:?}",
        progress.current_stage.as_log_str(),
        progress.active,
        progress.completed,
        progress.total,
        progress.current_app_id
    );
    if let Ok(mut guard) = ACTIVE_BATCH_PROGRESS.lock() {
        *guard = if progress.active {
            Some(progress.clone())
        } else {
            None
        };
    }
    let _ = app.emit(CLOUD_SYNC_BATCH_PROGRESS_EVENT, progress);
}

struct ClearBatchProgressOnDrop;

impl Drop for ClearBatchProgressOnDrop {
    fn drop(&mut self) {
        if let Ok(mut guard) = ACTIVE_BATCH_PROGRESS.lock() {
            *guard = None;
        }
    }
}

#[tauri::command]
pub fn cloud_get_status(app: tauri::AppHandle) -> Result<CloudStatusSnapshot, String> {
    build_status_snapshot(&app)
}

#[tauri::command]
pub async fn cloud_configure_provider(
    app: tauri::AppHandle,
    config: CloudProviderConfig,
    remote_name: Option<String>,
    remote_path: Option<String>,
) -> Result<CloudStatusSnapshot, String> {
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let rclone_exe = require_tool_ready(ExternalToolId::Rclone).map_err(String::from)?;

    let manager = SettingsManager::new(&app);
    let settings = manager.load();
    let effective_remote = remote_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.cloud_remote_name)
        .to_string();
    let effective_path = remote_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.cloud_remote_path)
        .to_string();

    let provider_id = config.provider_id().to_string();
    crate::desk_log_info!(
        "cloud",
        "Configuring cloud provider '{provider_id}' (remote='{effective_remote}', path='{effective_path}')"
    );

    let cfg_clone = config.clone();
    let remote_for_task = effective_remote.clone();
    let path_for_task = effective_path.clone();

    let configure_result = tauri::async_runtime::spawn_blocking(move || {
        let adapter = RcloneAdapter::new(
            rclone_exe,
            LocalAppPaths::cloud_rclone_config_path(),
            SystemProcessRunner,
        );
        if cfg_clone.is_interactive_oauth() {
            adapter.configure_interactive_oauth(&remote_for_task, &cfg_clone)?;
        } else {
            adapter.configure_non_interactive(&remote_for_task, &cfg_clone)?;
        }
        adapter.test_connection(&remote_for_task, &path_for_task)?;
        Ok::<(), CloudError>(())
    })
    .await
    .map_err(|e| format!("Cloud provider configuration task failed: {e}"))?;

    if let Err(err) = configure_result {
        let clean = sanitize_rclone_output(&err.to_string());
        crate::desk_log_warn!(
            "cloud",
            "Cloud provider '{provider_id}' configuration failed: {clean}"
        );
        return Err(clean);
    }

    let updated = manager.update("cloud_configure_provider", |s| {
        s.cloud_provider = provider_id.clone();
        s.cloud_remote_name = effective_remote;
        s.cloud_remote_path = effective_path;
        s.cloud_saves_enabled = true;
        Ok(())
    })?;

    crate::desk_log_info!(
        "cloud",
        "Cloud provider '{provider_id}' configured and verified"
    );

    let auto_backup_active =
        updated.cloud_auto_sync_on_exit && require_tool_ready(ExternalToolId::Ludusavi).is_ok();
    for path in crate::core::presence_config::aethercore_toml_paths(&app) {
        let _ = crate::core::cloud_config::set_auto_sync_on_exit_in_toml(&path, auto_backup_active);
    }

    build_status_snapshot(&app)
}

#[tauri::command]
pub fn cloud_cancel_auth() -> Result<bool, String> {
    let cancelled = cancel_active_oauth();
    crate::desk_log_info!("cloud", "cloud_cancel_auth requested (killed={cancelled})");
    Ok(cancelled)
}

#[tauri::command]
pub fn cloud_cancel_sync() -> Result<bool, String> {
    let cancelled = cancel_active_sync_process();
    crate::desk_log_info!("cloud", "cloud_cancel_sync requested (killed={cancelled})");
    Ok(cancelled)
}

#[tauri::command]
pub async fn cloud_test_connection(app: tauri::AppHandle) -> Result<bool, String> {
    let rclone_exe = require_tool_ready(ExternalToolId::Rclone).map_err(String::from)?;
    let settings = SettingsManager::new(&app).load();
    if settings.cloud_provider.trim().is_empty() {
        return Err("No cloud provider is configured yet.".to_string());
    }
    let remote_name = settings.cloud_remote_name;
    let remote_path = settings.cloud_remote_path;
    let provider = settings.cloud_provider;
    crate::desk_log_info!(
        "cloud",
        "Testing cloud connection for '{provider}' (remote='{remote_name}', path='{remote_path}')"
    );
    let result = tauri::async_runtime::spawn_blocking(move || {
        let adapter = RcloneAdapter::new(
            rclone_exe,
            LocalAppPaths::cloud_rclone_config_path(),
            SystemProcessRunner,
        );
        adapter.test_connection(&remote_name, &remote_path)
    })
    .await
    .map_err(|e| format!("Cloud connection test task failed: {e}"))?;
    if let Err(err) = result {
        let clean = sanitize_rclone_output(&err.to_string());
        crate::desk_log_warn!(
            "cloud",
            "Cloud connection test failed for '{provider}': {clean}"
        );
        return Err(clean);
    }
    crate::desk_log_info!("cloud", "Cloud connection test succeeded for '{provider}'");
    Ok(true)
}

/// Disconnects the active cloud provider without deleting local backups under
/// `<AetherData>/backup`, returning the updated `CloudStatusSnapshot`.
#[tauri::command]
pub async fn cloud_disconnect_provider(
    app: tauri::AppHandle,
) -> Result<CloudStatusSnapshot, String> {
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let manager = SettingsManager::new(&app);
    let current = manager.load();
    let remote_name = current.cloud_remote_name.clone();

    let _ = tauri::async_runtime::spawn_blocking(move || {
        if let Ok(rclone_exe) = require_tool_ready(ExternalToolId::Rclone) {
            let rclone = RcloneAdapter::new(
                rclone_exe,
                LocalAppPaths::cloud_rclone_config_path(),
                SystemProcessRunner,
            );
            let _ = rclone.delete_remote(&remote_name);
        }
    })
    .await;

    manager.update("cloud_disconnect_provider", |s| {
        s.cloud_provider = String::new();
        s.cloud_saves_enabled = false;
        Ok(())
    })?;
    crate::desk_log_info!(
        "cloud",
        "Disconnected cloud provider (local backups preserved)"
    );
    cloud_get_status(app)
}

/// Ensures `<AetherData>/backup` exists and opens it in Windows Explorer.
#[tauri::command]
pub fn cloud_open_backup_root() -> Result<(), String> {
    let root = LocalAppPaths::backup_root();
    fs::create_dir_all(&root)
        .map_err(|e| format!("Failed to create backup folder {}: {e}", root.display()))?;
    open_save_folder_in_explorer(&root)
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
    let dst_path = PathBuf::from(dst_str);

    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let backup_root = LocalAppPaths::backup_root();

    let report = tauri::async_runtime::spawn_blocking(move || {
        fs::create_dir_all(&backup_root)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", backup_root.display())))?;
        export_backup_root_to_zip(&backup_root, &dst_path)
    })
    .await
    .map_err(|e| format!("Backup export task failed: {e}"))?
    .map_err(String::from)?;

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
    let src_path = PathBuf::from(src_str);

    let settings = SettingsManager::new(&app).load();
    let max_safety = settings.cloud_safety_retention.clamp(1, 20) as usize;
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let backup_root = LocalAppPaths::backup_root();

    let report = tauri::async_runtime::spawn_blocking(move || {
        import_backup_archive_into_root(&src_path, &backup_root, max_safety)
    })
    .await
    .map_err(|e| format!("Backup import task failed: {e}"))?
    .map_err(String::from)?;

    Ok(Some(report))
}

#[derive(Debug, Clone, Copy, Default)]
struct BackupRunOptions {
    force_keep_local: bool,
    skip_manifest_update: bool,
    include_playtime_override: Option<bool>,
    scope_override: Option<SyncScopeFlags>,
}

fn resolve_game_install_dir(
    install_proj: &BTreeMap<u32, SteamInstallEntry>,
    app_id: u32,
) -> Option<PathBuf> {
    install_proj
        .get(&app_id)
        .filter(|e| !e.library_path.is_empty() && !e.install_dir.is_empty())
        .map(|e| {
            PathBuf::from(&e.library_path)
                .join("steamapps")
                .join("common")
                .join(&e.install_dir)
        })
}

fn scope_from_settings(
    settings: &crate::core::settings::AppSettings,
    scope_override: Option<SyncScopeFlags>,
) -> SyncScopeFlags {
    scope_override.unwrap_or(SyncScopeFlags {
        include_saves: settings.cloud_include_saves,
        include_achievements: settings.cloud_include_achievements,
        include_playtime: settings.cloud_include_playtime,
        include_lua_manifests: settings.cloud_include_lua_manifests,
    })
}

async fn cloud_backup_game_with_options(
    app: tauri::AppHandle,
    app_id: u32,
    opts: BackupRunOptions,
) -> Result<SyncRunResult, String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let settings = SettingsManager::new(&app).load();

    let _locks = acquire_cloud_sync_locks(&steam_root, app_id, "cloud_backup").await?;

    let app_handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        run_backup_game_blocking(&app_handle, &steam_root, &settings, app_id, opts)
    })
    .await
    .map_err(|e| format!("Cloud backup task failed: {e}"))?;

    if let Err(err) = &result {
        let clean = sanitize_rclone_output(&err.to_string());
        crate::desk_log_warn!("cloud", "Cloud backup failed for app {app_id}: {clean}");
    }
    result.map_err(String::from)
}

#[tauri::command]
pub async fn cloud_backup_game(
    app: tauri::AppHandle,
    app_id: u32,
    scope_override: Option<SyncScopeFlags>,
) -> Result<SyncRunResult, String> {
    cloud_backup_game_with_options(
        app,
        app_id,
        BackupRunOptions {
            scope_override,
            ..Default::default()
        },
    )
    .await
}

#[tauri::command]
pub async fn cloud_restore_game(
    app: tauri::AppHandle,
    app_id: u32,
    allow_steam_kill: bool,
    conflict_resolution: Option<CloudConflictResolution>,
    scope_override: Option<SyncScopeFlags>,
) -> Result<SyncRunResult, String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let settings = SettingsManager::new(&app).load();

    let scope = scope_from_settings(&settings, scope_override);
    if conflict_resolution != Some(CloudConflictResolution::KeepLocal) {
        let root = steam_root.clone();
        let game_running = tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::is_game_running(&root, app_id)
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))?;
        // Check GAME_RUNNING / STEAM_RUNNING guards before acquiring locks so
        // the UI gets an immediate prompt instead of waiting behind sync work.
        evaluate_sync_guards(
            app_id,
            CloudSyncDirection::Restore,
            scope,
            allow_steam_kill,
            game_running,
            is_steam_running(),
        )
        .map_err(|(_, err)| err.to_string())?;
    }

    let _locks = acquire_cloud_sync_locks(&steam_root, app_id, "cloud_restore").await?;

    let app_handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        if conflict_resolution == Some(CloudConflictResolution::KeepLocal) {
            return run_backup_game_blocking(
                &app_handle,
                &steam_root,
                &settings,
                app_id,
                BackupRunOptions {
                    force_keep_local: true,
                    scope_override,
                    ..Default::default()
                },
            );
        }
        run_restore_game_blocking(
            &app_handle,
            &steam_root,
            &settings,
            app_id,
            allow_steam_kill,
            conflict_resolution,
            scope_override,
        )
    })
    .await
    .map_err(|e| format!("Cloud restore task failed: {e}"))?;

    if let Err(err) = &result {
        let clean = sanitize_rclone_output(&err.to_string());
        crate::desk_log_warn!("cloud", "Cloud restore failed for app {app_id}: {clean}");
    }
    result.map_err(String::from)
}

#[tauri::command]
pub async fn cloud_sync_all(app: tauri::AppHandle) -> Result<Vec<SyncRunResult>, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let settings = SettingsManager::new(&app).load();

    let plugin_dir = steam_root.join("config").join("stplug-in");
    let mut app_ids = Vec::new();
    if let Ok(entries) = fs::read_dir(&plugin_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lua"))
            {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(id) = stem.parse::<u32>() {
                        if id > 0 {
                            app_ids.push(id);
                        }
                    }
                }
            }
        }
    }
    app_ids.sort_unstable();
    app_ids.dedup();
    if let Ok(sync_state) = load_or_init_state(&LocalAppPaths::state_dir()) {
        app_ids.retain(|id| !sync_state.apps.get(id).is_some_and(|s| s.excluded));
    }

    if app_ids.is_empty() && settings.cloud_provider.trim().is_empty() {
        return Ok(Vec::new());
    }

    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    reset_sync_cancel();

    let app_handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        run_sync_all_blocking(&app_handle, &steam_root, &settings, &app_ids)
    })
    .await
    .map_err(|e| format!("Cloud sync-all task failed: {e}"))?;

    if let Err(err) = &result {
        if !matches!(err, CloudError::Cancelled) {
            let clean = sanitize_rclone_output(&err.to_string());
            crate::desk_log_warn!("cloud", "Cloud sync-all failed: {clean}");
        }
    }
    result.map_err(String::from)
}

/// Fetches remote save metadata in a single `rclone copy` call and classifies
/// each known game against local sync checkpoints without running Ludusavi or
/// acquiring `cloud_sync.lock`.
#[tauri::command]
pub async fn cloud_fetch_remote_status(
    app: tauri::AppHandle,
) -> Result<Vec<RemoteAppStatus>, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let settings = SettingsManager::new(&app).load();
    if settings.cloud_provider.trim().is_empty() {
        return Ok(Vec::new());
    }

    let result = tauri::async_runtime::spawn_blocking(move || {
        run_fetch_remote_status_blocking(&steam_root, &settings)
    })
    .await
    .map_err(|e| format!("Cloud remote status task failed: {e}"))?;

    if let Err(err) = &result {
        let clean = sanitize_rclone_output(&err.to_string());
        crate::desk_log_warn!("cloud", "Cloud remote status check failed: {clean}");
    }
    result.map_err(String::from)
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
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let settings = SettingsManager::new(&app).load();

    let scope = scope_from_settings(&settings, scope_override);
    let game_running = {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::is_game_running(&root, app_id)
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))?
    };
    evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Backup,
        scope,
        false,
        game_running,
        is_steam_running(),
    )
    .map_err(|(_, err)| err.to_string())?;

    let _locks = acquire_cloud_sync_locks(&steam_root, app_id, "cloud_smart_sync").await?;

    let app_handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        run_smart_sync_game_blocking(
            &app_handle,
            &steam_root,
            &settings,
            app_id,
            allow_steam_kill,
            scope_override,
        )
    })
    .await
    .map_err(|e| format!("Cloud smart sync task failed: {e}"))?;

    if let Err(err) = &result {
        if !matches!(err, CloudError::Cancelled | CloudError::SteamRunning(_)) {
            let clean = sanitize_rclone_output(&err.to_string());
            crate::desk_log_warn!("cloud", "Cloud smart sync failed for app {app_id}: {clean}");
        }
    }
    result.map_err(String::from)
}

fn run_fetch_remote_status_blocking(
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
) -> Result<Vec<RemoteAppStatus>, CloudError> {
    let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
    let rclone = RcloneAdapter::new(
        rclone_exe,
        LocalAppPaths::cloud_rclone_config_path(),
        SystemProcessRunner,
    )
    .with_provider(&settings.cloud_provider);

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let remote_index =
        fetch_remote_index(&rclone, &remote_base, &LocalAppPaths::cloud_staging_dir())?;

    let sync_state = load_or_init_state(&state_dir)?;
    let local_entries = build_backup_game_entries(steam_root, &data_root, &sync_state);
    let apps_with_local_saves: std::collections::HashSet<u32> = local_entries
        .iter()
        .filter(|entry| entry.local_backup_bytes.is_some())
        .map(|entry| entry.app_id)
        .collect();
    let apps_with_local_lua: std::collections::HashSet<u32> = local_entries
        .iter()
        .filter(|entry| entry.has_local_lua)
        .map(|entry| entry.app_id)
        .collect();
    let mut all_app_ids = std::collections::BTreeSet::new();
    for entry in &local_entries {
        all_app_ids.insert(entry.app_id);
    }
    for &app_id in remote_index.apps.keys() {
        all_app_ids.insert(app_id);
    }

    let scope = scope_from_settings(settings, None);
    let account_id = resolve_active_account_id(steam_root);
    let artifact_opts = ArtifactSyncOptions {
        include_achievements: scope.include_achievements,
        include_playtime: false,
        include_lua_manifests: scope.include_lua_manifests,
    };
    let artifacts_enabled = scope.include_lua_manifests || scope.include_achievements;

    let statuses = all_app_ids
        .into_iter()
        .map(|app_id| {
            let local_aether_sha = if artifacts_enabled {
                let collected = collect_app_artifacts_with_steam(
                    &data_root,
                    Some(steam_root),
                    app_id,
                    account_id,
                    artifact_opts,
                );
                hash_collected_artifacts(&collected, artifact_opts)
            } else {
                None
            };
            classify_remote_status(
                app_id,
                sync_state.apps.get(&app_id),
                remote_index.apps.get(&app_id),
                RemoteStatusContext {
                    scope,
                    has_local_save_backup: apps_with_local_saves.contains(&app_id),
                    has_local_lua: apps_with_local_lua.contains(&app_id),
                    local_aether_sha: local_aether_sha.as_deref(),
                },
            )
        })
        .collect();
    Ok(statuses)
}

fn run_smart_sync_game_blocking(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    allow_steam_kill: bool,
    scope_override: Option<SyncScopeFlags>,
) -> Result<SyncRunResult, CloudError> {
    run_smart_sync_game_inner(
        app,
        steam_root,
        settings,
        app_id,
        allow_steam_kill,
        scope_override,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_smart_sync_game_inner(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    allow_steam_kill: bool,
    scope_override: Option<SyncScopeFlags>,
    shared_index: Option<&mut RemoteCloudIndex>,
) -> Result<SyncRunResult, CloudError> {
    let has_cloud = !settings.cloud_provider.trim().is_empty();
    let scope = scope_from_settings(settings, scope_override);
    // Re-check running-game guard after all locks are held to close the
    // TOCTOU window where the user launches the game while waiting on locks.
    let game_running = crate::core::steam_process::is_game_running(steam_root, app_id);
    if let Err((phase, err)) = evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Backup,
        scope,
        false,
        game_running,
        is_steam_running(),
    ) {
        crate::desk_log_warn!(
            "cloud",
            "sm=cloud_sync event=recheck_blocked app_id={} phase={:?}",
            app_id,
            phase
        );
        return Err(err);
    }
    let data_root = LocalAppPaths::data_root();
    let has_local_lua = has_local_lua_for_app(steam_root, &data_root, app_id);
    if !has_cloud {
        return run_backup_game_inner(
            app,
            steam_root,
            settings,
            app_id,
            BackupRunOptions {
                scope_override,
                ..Default::default()
            },
            shared_index,
        );
    }
    if !scope.include_saves {
        let remote_meta: Option<SaveMachineMeta> = if let Some(idx) = shared_index.as_deref() {
            idx.apps.get(&app_id).cloned()
        } else {
            let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
            let rclone = RcloneAdapter::new(
                rclone_exe,
                LocalAppPaths::cloud_rclone_config_path(),
                SystemProcessRunner,
            )
            .with_provider(&settings.cloud_provider);
            let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
            fetch_remote_index(&rclone, &remote_base, &LocalAppPaths::cloud_staging_dir())?
                .apps
                .remove(&app_id)
        };
        if !has_local_lua && remote_meta.is_some() {
            return run_restore_game_inner(
                app,
                steam_root,
                settings,
                app_id,
                allow_steam_kill,
                None,
                scope_override,
                shared_index.as_deref(),
            );
        }
        return run_backup_game_inner(
            app,
            steam_root,
            settings,
            app_id,
            BackupRunOptions {
                scope_override,
                ..Default::default()
            },
            shared_index,
        );
    }

    let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
    let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
    let rclone = RcloneAdapter::new(
        rclone_exe,
        LocalAppPaths::cloud_rclone_config_path(),
        SystemProcessRunner,
    )
    .with_provider(&settings.cloud_provider);

    let state_dir = LocalAppPaths::state_dir();
    let staging_saves = LocalAppPaths::cloud_staging_dir().join("saves");
    fs::create_dir_all(&staging_saves)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_saves.display())))?;

    let mut sync_state = load_or_init_state(&state_dir)?;
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let now = now_secs();
    let account_id = resolve_active_account_id(steam_root);

    let remote_meta: Option<SaveMachineMeta> = if let Some(idx) = shared_index.as_deref() {
        idx.apps.get(&app_id).cloned()
    } else {
        fetch_remote_index(&rclone, &remote_base, &LocalAppPaths::cloud_staging_dir())?
            .apps
            .remove(&app_id)
    };

    let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
    let base_cfg = LudusaviConfig {
        backup_path: staging_saves.clone(),
        format: LudusaviBackupFormat::Zip,
        redirects: Vec::new(),
        steam_root: Some(steam_root.to_path_buf()),
        custom_games: Vec::new(),
    };
    write_config_yaml(&ludusavi_cfg_dir, &base_cfg)?;

    let ludusavi =
        LudusaviAdapter::new(ludusavi_exe, ludusavi_cfg_dir.clone(), SystemProcessRunner)
            .with_skip_manifest_update(shared_index.is_some());
    let custom_paths = sync_state
        .apps
        .get(&app_id)
        .map(|s| s.custom_save_paths.clone())
        .unwrap_or_default();
    let ufs_cfg = read_app_ufs_config(steam_root, app_id);
    let install_proj = SteamLibraryScanner::new(steam_root).install_projection();
    let path_env = WindowsPathEnv::from_system(
        steam_root,
        account_id.map(|id| id.to_string()),
        resolve_game_install_dir(&install_proj, app_id),
    );
    let target = resolve_save_target_with_finder(
        app_id,
        &custom_paths,
        ufs_cfg.as_ref(),
        &path_env,
        |id| ludusavi.find_by_steam_id(id),
    )?;
    let resolved_save_source = target.source;
    record_save_source(&mut sync_state, app_id, target.source);

    let mut local_summary: Option<(String, u64, u64)> = None;
    let resolved_game_name = target.game_name.clone();
    if let Some(game_name) = target.game_name.clone() {
        if let Some(custom_game) = target.to_custom_game() {
            let mut cfg_with_custom = base_cfg;
            cfg_with_custom.custom_games = vec![custom_game];
            write_config_yaml(&ludusavi_cfg_dir, &cfg_with_custom)?;
        }
        let game_staging_dir = staging_saves.join(&game_name);
        let _ = fs::remove_dir_all(&game_staging_dir);
        let _ = ludusavi.backup(&game_name, false)?;
        if dir_has_files(&game_staging_dir) {
            local_summary = Some(summarize_directory_contents(&game_staging_dir)?);
        }
    }

    let last_synced_sha = sync_state
        .apps
        .get(&app_id)
        .and_then(|s| s.last_synced_sha.as_deref());
    let last_synced_aether = sync_state
        .apps
        .get(&app_id)
        .and_then(|s| s.last_synced_aether_sha.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let artifact_opts = ArtifactSyncOptions {
        include_achievements: scope.include_achievements,
        include_playtime: false,
        include_lua_manifests: scope.include_lua_manifests,
    };
    let artifacts_enabled = scope.include_lua_manifests || scope.include_achievements;
    let local_aether_sha = if artifacts_enabled {
        let collected = collect_app_artifacts_with_steam(
            &data_root,
            Some(steam_root),
            app_id,
            account_id,
            artifact_opts,
        );
        hash_collected_artifacts(&collected, artifact_opts)
    } else {
        None
    };
    let remote_aether_sha = remote_meta
        .as_ref()
        .and_then(|m| m.aether_sha256.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut decision = decide_smart_sync(
        remote_meta.as_ref().map(|m| m.content_sha256.as_str()),
        local_summary.as_ref().map(|(sha, _, _)| sha.as_str()),
        last_synced_sha,
    );
    // Cloud-only games (no local .lua yet) must restore from the cloud even when
    // the remote entry only contains Aether artifacts (empty save SHA) or when
    // saves already match.
    if !has_local_lua
        && remote_meta.is_some()
        && ((decision == SmartSyncDecision::Backup && local_summary.is_none())
            || (decision == SmartSyncDecision::UpToDate && scope.include_lua_manifests))
    {
        decision = SmartSyncDecision::Restore;
    } else if decision == SmartSyncDecision::UpToDate && artifacts_enabled {
        let local_art = local_aether_sha.as_deref();
        if local_art != remote_aether_sha {
            if remote_aether_sha.is_some()
                && (local_art.is_none() || last_synced_aether == local_art)
            {
                decision = SmartSyncDecision::Restore;
            } else if local_art.is_some() {
                decision = SmartSyncDecision::Backup;
            }
        }
    }

    crate::desk_log_info!(
        "cloud",
        "Smart sync decision for app {app_id}: {:?} (remote={}, local={})",
        decision,
        remote_meta.is_some(),
        local_summary.is_some()
    );

    match decision {
        SmartSyncDecision::UpToDate => {
            if let Some(remote) = remote_meta {
                record_sync_checkpoint(
                    &mut sync_state,
                    app_id,
                    resolved_game_name.or(remote.ludusavi_game_name),
                    remote.content_sha256,
                    now,
                    CloudSyncDirection::Backup,
                );
                save_state(&state_dir, &sync_state)?;
            }
            Ok(SyncRunResult {
                app_id,
                phase: AppSyncPhase::Synced,
                direction: CloudSyncDirection::Backup,
                conflict: None,
                synced_at: Some(now),
                message: "Saves are already up to date.".to_string(),
                saves_synced: false,
                artifacts_synced: false,
                save_source: resolved_save_source,
            })
        }
        SmartSyncDecision::Conflict => {
            let remote = remote_meta.expect("Conflict decision requires remote metadata");
            let (local_sha, local_file_count, local_total_bytes) =
                local_summary.expect("Conflict decision requires local saves");
            let conflict = CloudConflictInfo {
                app_id,
                local_sha256: local_sha,
                local_updated_at: now,
                local_machine_id: sync_state.machine_id.clone(),
                remote_sha256: remote.content_sha256,
                remote_updated_at: remote.updated_at,
                remote_machine_id: remote.machine_id,
                local_machine_name: Some(current_machine_name()),
                local_file_count: Some(local_file_count),
                local_total_bytes: Some(local_total_bytes),
                remote_machine_name: remote.machine_name,
                remote_file_count: remote.file_count,
                remote_total_bytes: remote.total_bytes,
            };
            record_pending_conflict(&mut sync_state, conflict.clone());
            save_state(&state_dir, &sync_state)?;
            Ok(SyncRunResult {
                app_id,
                phase: AppSyncPhase::Conflict,
                direction: CloudSyncDirection::Backup,
                conflict: Some(conflict),
                synced_at: None,
                message: "Local and cloud saves have both changed. Choose which version to keep."
                    .to_string(),
                saves_synced: false,
                artifacts_synced: false,
                save_source: resolved_save_source,
            })
        }
        SmartSyncDecision::Backup => run_backup_game_inner(
            app,
            steam_root,
            settings,
            app_id,
            BackupRunOptions {
                scope_override,
                skip_manifest_update: true,
                ..Default::default()
            },
            shared_index,
        ),
        SmartSyncDecision::Restore => run_restore_game_inner(
            app,
            steam_root,
            settings,
            app_id,
            allow_steam_kill,
            None,
            scope_override,
            shared_index.as_deref(),
        ),
    }
}

fn run_sync_all_blocking(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_ids: &[u32],
) -> Result<Vec<SyncRunResult>, CloudError> {
    let _proc_lock =
        CloudProcessLock::acquire_with_timeout(&LocalAppPaths::state_dir(), PROCESS_LOCK_TIMEOUT)?;
    let _batch_guard = ClearBatchProgressOnDrop;

    let has_cloud = !settings.cloud_provider.trim().is_empty();
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let rclone = if has_cloud {
        let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
        Some(
            RcloneAdapter::new(
                rclone_exe,
                LocalAppPaths::cloud_rclone_config_path(),
                SystemProcessRunner,
            )
            .with_provider(&settings.cloud_provider),
        )
    } else {
        None
    };

    emit_batch_progress(
        app,
        CloudSyncBatchProgress {
            active: true,
            completed: 0,
            total: app_ids.len(),
            current_app_id: None,
            current_stage: if has_cloud {
                BatchStage::FetchingRemoteIndex
            } else {
                BatchStage::ScanningGames
            },
            synced: 0,
            conflicts: 0,
            failed: 0,
            cancelled: false,
        },
    );

    let mut remote_index = if let Some(ref rc) = rclone {
        fetch_remote_index(rc, &remote_base, &LocalAppPaths::cloud_staging_dir())?
    } else {
        RemoteCloudIndex::default()
    };

    let mut merged_ids: Vec<u32> = app_ids.to_vec();
    if has_cloud {
        let excluded_state = load_or_init_state(&LocalAppPaths::state_dir()).unwrap_or_default();
        for &remote_app_id in remote_index.apps.keys() {
            if remote_app_id > 0
                && !excluded_state
                    .apps
                    .get(&remote_app_id)
                    .is_some_and(|s| s.excluded)
            {
                merged_ids.push(remote_app_id);
            }
        }
        merged_ids.sort_unstable();
        merged_ids.dedup();
    }

    let total = merged_ids.len();
    if total == 0 {
        return Ok(Vec::new());
    }

    let mut results = Vec::with_capacity(total);
    let mut synced_count = 0usize;
    let mut conflict_count = 0usize;
    let mut failed_count = 0usize;
    let mut completed = 0usize;

    crate::desk_log_info!(
        "cloud",
        "Starting 3-way sync-all for {total} game(s) (cloud={has_cloud})"
    );

    for (idx, &app_id) in merged_ids.iter().enumerate() {
        if is_sync_cancelled() {
            crate::desk_log_info!(
                "cloud",
                "Sync-all cancelled after {completed}/{total} game(s)"
            );
            break;
        }

        emit_batch_progress(
            app,
            CloudSyncBatchProgress {
                active: true,
                completed: idx,
                total,
                current_app_id: Some(app_id),
                current_stage: BatchStage::SyncingGame,
                synced: synced_count,
                conflicts: conflict_count,
                failed: failed_count,
                cancelled: false,
            },
        );

        let step_scope = SyncScopeFlags {
            include_saves: settings.cloud_include_saves,
            include_achievements: settings.cloud_include_achievements,
            include_playtime: settings.cloud_include_playtime && idx == 0,
            include_lua_manifests: settings.cloud_include_lua_manifests,
        };

        let _game_guard = match tauri::async_runtime::block_on(
            crate::core::game_mutations::acquire(steam_root, app_id, "cloud_sync_all"),
        ) {
            Ok(guard) => guard,
            Err(err) => {
                failed_count += 1;
                results.push(SyncRunResult {
                    app_id,
                    phase: AppSyncPhase::Failed,
                    direction: CloudSyncDirection::Backup,
                    conflict: None,
                    synced_at: None,
                    message: format!("Game {app_id} is busy: {err}"),
                    saves_synced: false,
                    artifacts_synced: false,
                    save_source: SavePathSource::None,
                });
                completed = idx + 1;
                continue;
            }
        };

        let outcome = if has_cloud {
            run_smart_sync_game_inner(
                app,
                steam_root,
                settings,
                app_id,
                false,
                Some(step_scope),
                Some(&mut remote_index),
            )
        } else {
            run_backup_game_inner(
                app,
                steam_root,
                settings,
                app_id,
                BackupRunOptions {
                    scope_override: Some(step_scope),
                    skip_manifest_update: idx > 0,
                    ..Default::default()
                },
                None,
            )
        };

        match outcome {
            Ok(res) => {
                match res.phase {
                    AppSyncPhase::Conflict => conflict_count += 1,
                    AppSyncPhase::Failed => failed_count += 1,
                    _ => synced_count += 1,
                }
                results.push(res);
            }
            Err(CloudError::Cancelled) => break,
            Err(CloudError::SteamRunning(msg)) => {
                // In batch 3-way sync, if Steam is open during a CloudNewer restore
                // that includes achievements/playtime, fall back to saves-only restore.
                let saves_only = SyncScopeFlags {
                    include_saves: settings.cloud_include_saves,
                    include_achievements: false,
                    include_playtime: false,
                    include_lua_manifests: false,
                };
                if has_cloud && saves_only.include_saves {
                    match run_restore_game_inner(
                        app,
                        steam_root,
                        settings,
                        app_id,
                        false,
                        None,
                        Some(saves_only),
                        Some(&remote_index),
                    ) {
                        Ok(res) => {
                            synced_count += 1;
                            results.push(res);
                        }
                        Err(err) => {
                            failed_count += 1;
                            results.push(SyncRunResult {
                                app_id,
                                phase: AppSyncPhase::Failed,
                                direction: CloudSyncDirection::Restore,
                                conflict: None,
                                synced_at: None,
                                message: err.to_string(),
                                saves_synced: false,
                                artifacts_synced: false,
                                save_source: SavePathSource::None,
                            });
                        }
                    }
                } else {
                    failed_count += 1;
                    results.push(SyncRunResult {
                        app_id,
                        phase: AppSyncPhase::Failed,
                        direction: CloudSyncDirection::Restore,
                        conflict: None,
                        synced_at: None,
                        message: format!("STEAM_RUNNING:{msg}"),
                        saves_synced: false,
                        artifacts_synced: false,
                        save_source: SavePathSource::None,
                    });
                }
            }
            Err(err) => {
                failed_count += 1;
                let clean = sanitize_rclone_output(&err.to_string());
                crate::desk_log_warn!("cloud", "Sync-all failed for app {app_id}: {clean}");
                results.push(SyncRunResult {
                    app_id,
                    phase: AppSyncPhase::Failed,
                    direction: CloudSyncDirection::Backup,
                    conflict: None,
                    synced_at: None,
                    message: err.to_string(),
                    saves_synced: false,
                    artifacts_synced: false,
                    save_source: SavePathSource::None,
                });
            }
        }

        completed = idx + 1;
    }

    let cancelled = is_sync_cancelled();
    crate::desk_log_info!(
        "cloud",
        "sm=cloud_batch event=finish completed={completed}/{total} synced={synced_count} conflicts={conflict_count} failed={failed_count} cancelled={cancelled}"
    );
    emit_batch_progress(
        app,
        CloudSyncBatchProgress {
            active: false,
            completed: if cancelled { completed } else { total },
            total,
            current_app_id: None,
            current_stage: if cancelled {
                BatchStage::Cancelled
            } else {
                BatchStage::Completed
            },
            synced: synced_count,
            conflicts: conflict_count,
            failed: failed_count,
            cancelled,
        },
    );

    if cancelled {
        return Err(CloudError::Cancelled);
    }

    crate::desk_log_info!(
        "cloud",
        "Cloud sync-all finished: {synced_count} synced, {conflict_count} conflict(s), {failed_count} failed"
    );
    Ok(results)
}

/// Catalog entry returned by `cloud_list_backup_games` for the Backup view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupGameEntry {
    pub app_id: u32,
    pub name: String,
    pub save_source: SavePathSource,
    pub resolved_paths: Vec<String>,
    pub custom_save_paths: Vec<String>,
    pub ludusavi_game_name: Option<String>,
    pub last_synced_at: Option<u64>,
    pub last_direction: Option<CloudSyncDirection>,
    pub pending_conflict: Option<CloudConflictInfo>,
    pub has_local_lua: bool,
    pub has_local_achievements: bool,
    pub local_backup_bytes: Option<u64>,
    pub local_backup_updated_at: Option<u64>,
    pub image_url: Option<String>,
    pub excluded: bool,
}

fn read_lua_comment_title(lua_path: &Path) -> Option<String> {
    let raw = fs::read_to_string(lua_path).ok()?;
    let first = raw.lines().next()?.trim();
    let rest = first.strip_prefix("--")?.trim();
    if rest.is_empty() || rest.len() > 120 {
        return None;
    }
    Some(rest.to_string())
}

fn has_local_lua_for_app(steam_root: &Path, data_root: &Path, app_id: u32) -> bool {
    let lua_path = steam_root
        .join("config")
        .join("stplug-in")
        .join(format!("{app_id}.lua"));
    let backup_lua_path = data_root
        .join("backup")
        .join(app_id.to_string())
        .join("lua")
        .join(format!("{app_id}.lua"));
    lua_path.is_file() || backup_lua_path.is_file()
}

fn resolve_display_game_name(
    steam_root: &Path,
    app_id: u32,
    ufs_name: Option<&str>,
    ludusavi_name: Option<&str>,
) -> Option<String> {
    ufs_name
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            ludusavi_name
                .filter(|s| !s.trim().is_empty() && !is_synthetic_custom_game_name(s))
                .map(str::to_string)
        })
        .or_else(|| {
            let lua_path = steam_root
                .join("config")
                .join("stplug-in")
                .join(format!("{app_id}.lua"));
            read_lua_comment_title(&lua_path)
        })
}

fn build_backup_game_entries(
    steam_root: &Path,
    data_root: &Path,
    sync_state: &crate::cloud::state::CloudSyncState,
) -> Vec<BackupGameEntry> {
    let plugin_dir = steam_root.join("config").join("stplug-in");
    let mut id_set: BTreeSet<u32> = BTreeSet::new();

    if let Ok(entries) = fs::read_dir(&plugin_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lua"))
            {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(id) = stem.parse::<u32>() {
                        if id > 0 {
                            id_set.insert(id);
                        }
                    }
                }
            }
        }
    }
    for &app_id in sync_state.apps.keys() {
        if app_id > 0 {
            id_set.insert(app_id);
        }
    }

    if id_set.is_empty() {
        return Vec::new();
    }

    let app_ids: Vec<u32> = id_set.into_iter().collect();
    let ufs_configs = read_apps_ufs_configs(steam_root, &app_ids);
    let install_proj = SteamLibraryScanner::new(steam_root).install_projection();
    let account_id = resolve_active_account_id(steam_root);
    let account_str = account_id.map(|id| id.to_string());
    let cache_dir = data_root.join("cache");
    let name_resolver = crate::steam::app_names::SteamAppNameResolver::new(&cache_dir);
    let cached_heroes = name_resolver.cached_hero_image_urls(app_ids.clone());
    let cached_images = name_resolver.cached_image_urls(app_ids.clone());
    let game_info_cache = crate::game_info::cache::GameInfoCache::new(
        &cache_dir,
        env!("CARGO_PKG_VERSION").to_string(),
    );

    let mut entries = Vec::with_capacity(app_ids.len());
    for app_id in app_ids {
        let app_state = sync_state.apps.get(&app_id);
        let ufs_cfg = ufs_configs.get(&app_id);
        let custom_paths = app_state
            .map(|s| s.custom_save_paths.clone())
            .unwrap_or_default();
        let cached_ludusavi = app_state.and_then(|s| s.ludusavi_game_name.as_deref());
        let path_env = WindowsPathEnv::from_system(
            steam_root,
            account_str.clone(),
            resolve_game_install_dir(&install_proj, app_id),
        );
        let target =
            resolve_save_target_fast(app_id, &custom_paths, cached_ludusavi, ufs_cfg, &path_env);

        let lua_path = plugin_dir.join(format!("{app_id}.lua"));
        let backup_lua_path = data_root
            .join("backup")
            .join(app_id.to_string())
            .join("lua")
            .join(format!("{app_id}.lua"));
        let has_local_lua = lua_path.is_file() || backup_lua_path.is_file();
        let has_local_achievements = dir_has_files(
            &data_root
                .join("backup")
                .join(app_id.to_string())
                .join("achievements"),
        );

        let name = ufs_cfg
            .and_then(|c| c.name.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                cached_ludusavi
                    .filter(|s| !s.trim().is_empty() && !is_synthetic_custom_game_name(s))
                    .map(str::to_string)
            })
            .or_else(|| read_lua_comment_title(&lua_path))
            .unwrap_or_else(|| format!("App {app_id}"));

        let local_save_info = read_local_save_info(&data_root.join("backup"), app_id);
        let image_url = cached_heroes
            .get(&app_id)
            .cloned()
            .or_else(|| cached_images.get(&app_id).cloned())
            .or_else(|| game_info_cache.get(app_id).and_then(|info| info.image_url))
            .filter(|url| !url.trim().is_empty());

        entries.push(BackupGameEntry {
            app_id,
            name,
            save_source: target.source,
            resolved_paths: target.custom_files,
            custom_save_paths: custom_paths,
            ludusavi_game_name: app_state.and_then(|s| s.ludusavi_game_name.clone()),
            last_synced_at: app_state.and_then(|s| s.last_synced_at),
            last_direction: app_state.and_then(|s| s.last_direction),
            pending_conflict: app_state.and_then(|s| s.pending_conflict.clone()),
            has_local_lua,
            has_local_achievements,
            local_backup_bytes: local_save_info.as_ref().map(|info| info.archive_bytes),
            local_backup_updated_at: local_save_info.as_ref().map(|info| info.updated_at),
            image_url,
            excluded: app_state.is_some_and(|s| s.excluded),
        });
    }

    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
    entries
}

fn set_custom_save_paths_in_state(
    state: &mut crate::cloud::state::CloudSyncState,
    app_id: u32,
    raw_paths: &[String],
) -> Vec<String> {
    let normalized = normalize_custom_paths(raw_paths);
    let entry = state.apps.entry(app_id).or_insert_with(|| AppCloudState {
        app_id,
        ..Default::default()
    });
    entry.custom_save_paths = normalized.clone();
    if normalized.is_empty() {
        if entry.save_source == Some(SavePathSource::Custom) {
            entry.save_source = None;
        }
    } else {
        entry.save_source = Some(SavePathSource::Custom);
    }
    normalized
}

/// Lists all managed games with their resolved save source, sync checkpoint, and
/// local artifact status for the Backup view.
#[tauri::command]
pub async fn cloud_list_backup_games(
    app: tauri::AppHandle,
) -> Result<Vec<BackupGameEntry>, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();

    tauri::async_runtime::spawn_blocking(move || {
        let sync_state = load_or_init_state(&state_dir).unwrap_or_default();
        Ok::<Vec<BackupGameEntry>, String>(build_backup_game_entries(
            &steam_root,
            &data_root,
            &sync_state,
        ))
    })
    .await
    .map_err(|e| format!("Failed to list backup games: {e}"))?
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
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let settings = SettingsManager::new(&app).load();
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;

    tauri::async_runtime::spawn_blocking(move || -> Result<(), CloudError> {
        let state_dir = LocalAppPaths::state_dir();
        let _proc_lock = CloudProcessLock::acquire_with_timeout(&state_dir, PROCESS_LOCK_TIMEOUT)?;
        let mut sync_state = load_or_init_state(&state_dir)?;
        let entry = sync_state.apps.entry(app_id).or_insert_with(|| AppCloudState {
            app_id,
            ..Default::default()
        });
        entry.excluded = excluded;

        if excluded && delete_backup {
            let local_saves_dir = LocalAppPaths::backup_app_saves_dir(app_id);
            if local_saves_dir.exists() {
                fs::remove_dir_all(&local_saves_dir).map_err(|e| {
                    CloudError::Io(format!("remove {}: {e}", local_saves_dir.display()))
                })?;
            }
            entry.last_synced_sha = None;
            entry.pending_conflict = None;

            if !settings.cloud_provider.trim().is_empty() {
                if let Ok(rclone_exe) = require_tool_ready(ExternalToolId::Rclone) {
                    let rclone = RcloneAdapter::new(
                        rclone_exe,
                        LocalAppPaths::cloud_rclone_config_path(),
                        SystemProcessRunner,
                    )
                    .with_provider(&settings.cloud_provider);
                    let remote_base =
                        remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
                    let _ = rclone.delete_file_optional(&format!(
                        "{remote_base}/games/{app_id}/saves.zip"
                    ))?;
                    remove_remote_index_entry(
                        &rclone,
                        &remote_base,
                        &LocalAppPaths::cloud_staging_dir(),
                        app_id,
                    )?;
                }
            }
        }

        save_state(&state_dir, &sync_state)?;
        crate::desk_log_info!(
            "cloud",
            "Updated backup exclusion for app {app_id}: excluded={excluded}, delete_backup={delete_backup}"
        );
        Ok(())
    })
    .await
    .map_err(|e| format!("Failed to update exclusion for app {app_id}: {e}"))?
    .map_err(String::from)
}

/// Sets or clears manual custom save folder overrides for a specific Steam AppID.
#[tauri::command]
pub async fn cloud_set_custom_save_paths(
    app_id: u32,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let state_dir = LocalAppPaths::state_dir();

    tauri::async_runtime::spawn_blocking(move || {
        let _proc_lock = CloudProcessLock::acquire_with_timeout(&state_dir, PROCESS_LOCK_TIMEOUT)?;
        let mut sync_state = load_or_init_state(&state_dir)?;
        let normalized = set_custom_save_paths_in_state(&mut sync_state, app_id, &paths);
        save_state(&state_dir, &sync_state)?;
        Ok::<Vec<String>, CloudError>(normalized)
    })
    .await
    .map_err(|e| format!("Failed to save custom paths: {e}"))?
    .map_err(String::from)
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

/// Strips trailing glob segments (`*`, `?`) from a resolved save path/pattern so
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
fn pick_openable_save_folder(paths: &[String]) -> Option<PathBuf> {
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

fn open_save_folder_in_explorer(folder: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer")
            .arg(folder)
            .creation_flags(crate::cloud::runner::CREATE_NO_WINDOW)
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

/// Opens the resolved local save folder for `app_id` in the OS file manager.
#[tauri::command]
pub async fn cloud_open_save_folder(app: tauri::AppHandle, app_id: u32) -> Result<(), String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let state_dir = LocalAppPaths::state_dir();

    tauri::async_runtime::spawn_blocking(move || {
        let sync_state = load_or_init_state(&state_dir).unwrap_or_default();
        let app_state = sync_state.apps.get(&app_id);
        let custom_paths = app_state
            .map(|s| s.custom_save_paths.clone())
            .unwrap_or_default();
        let cached_ludusavi = app_state.and_then(|s| s.ludusavi_game_name.as_deref());
        let ufs_cfg = read_app_ufs_config(&steam_root, app_id);
        let install_proj = SteamLibraryScanner::new(&steam_root).install_projection();
        let account_str = resolve_active_account_id(&steam_root).map(|id| id.to_string());
        let path_env = WindowsPathEnv::from_system(
            &steam_root,
            account_str,
            resolve_game_install_dir(&install_proj, app_id),
        );
        let target = resolve_save_target_fast(
            app_id,
            &custom_paths,
            cached_ludusavi,
            ufs_cfg.as_ref(),
            &path_env,
        );
        let folder = pick_openable_save_folder(&target.custom_files)
            .ok_or_else(|| format!("No local save folder found for App {app_id}."))?;
        open_save_folder_in_explorer(&folder)
    })
    .await
    .map_err(|e| format!("Failed to open save folder: {e}"))?
}

#[tauri::command]
pub fn cloud_list_safety_backups(app_id: u32) -> Result<Vec<SafetyBackupInfo>, String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    Ok(list_safety_snapshots(
        &LocalAppPaths::backup_app_safety_dir(app_id),
        app_id,
    ))
}

#[tauri::command]
pub async fn cloud_restore_safety_backup(
    app: tauri::AppHandle,
    app_id: u32,
    snapshot_id: String,
    allow_steam_kill: bool,
) -> Result<(), String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let proc_lock = tauri::async_runtime::spawn_blocking(move || {
        CloudProcessLock::acquire_with_timeout(&LocalAppPaths::state_dir(), PROCESS_LOCK_TIMEOUT)
    })
    .await
    .map_err(|e| format!("Failed to acquire cloud process lock: {e}"))?
    .map_err(|e| sanitize_rclone_output(&e.to_string()))?;
    let _game_guard = crate::core::game_mutations::acquire(&steam_root, app_id, "cloud_safety")
        .await
        .map_err(|e| format!("Game {app_id} is busy: {e}"))?;

    let result = tauri::async_runtime::spawn_blocking(move || {
        default_steam_gate(&steam_root, allow_steam_kill).map_err(|msg| {
            if msg.starts_with("STEAM_RUNNING:") {
                CloudError::SteamRunning(
                    msg.trim_start_matches("STEAM_RUNNING:").trim().to_string(),
                )
            } else {
                CloudError::ProcessFailed {
                    tool: "steam".to_string(),
                    detail: msg,
                }
            }
        })?;
        let restored_save_games = restore_safety_snapshot_files(
            &LocalAppPaths::backup_app_safety_dir(app_id),
            &LocalAppPaths::data_root(),
            app_id,
            &snapshot_id,
        )?;

        if !restored_save_games.is_empty() {
            let sync_state = load_or_init_state(&LocalAppPaths::state_dir())?;
            let app_state = sync_state.apps.get(&app_id);
            let state_game_name = app_state.and_then(|s| s.ludusavi_game_name.as_deref());
            let staging_saves = LocalAppPaths::cloud_staging_dir().join("saves");
            let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
            let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
            let base_cfg = LudusaviConfig {
                backup_path: staging_saves.clone(),
                format: LudusaviBackupFormat::Zip,
                redirects: Vec::new(),
                steam_root: Some(steam_root.clone()),
                custom_games: Vec::new(),
            };
            write_config_yaml(&ludusavi_cfg_dir, &base_cfg)?;
            let ludusavi =
                LudusaviAdapter::new(ludusavi_exe, ludusavi_cfg_dir.clone(), SystemProcessRunner)
                    .with_skip_manifest_update(true);

            let selected_name =
                select_safety_restore_game_name(&restored_save_games, state_game_name).or_else(
                    || {
                        ludusavi
                            .find_by_steam_id(app_id)
                            .ok()
                            .flatten()
                            .filter(|found| restored_save_games.iter().any(|g| g == found))
                    },
                );

            if let Some(game_name) = selected_name {
                let game_staging_dir = staging_saves.join(&game_name);
                if dir_has_files(&game_staging_dir) {
                    let custom_paths = app_state
                        .map(|s| s.custom_save_paths.clone())
                        .unwrap_or_default();
                    if !custom_paths.is_empty() {
                        let mut cfg_with_custom = base_cfg;
                        cfg_with_custom.custom_games = vec![LudusaviCustomGame {
                            name: game_name.clone(),
                            files: custom_paths,
                        }];
                        write_config_yaml(&ludusavi_cfg_dir, &cfg_with_custom)?;
                    }
                    let restore_resp = ludusavi.restore(&game_name, false)?;
                    let (decision, file_count) = summarize_game_entry(&restore_resp, &game_name);
                    crate::desk_log_info!(
                        "cloud",
                        "Safety backup Ludusavi restore for app {app_id} ({game_name}, snapshot={snapshot_id}): processed_games={}, processed_bytes={}, decision={decision}, files={file_count}",
                        restore_resp.overall.processed_games,
                        restore_resp.overall.processed_bytes
                    );
                    if !ludusavi_restore_succeeded(&restore_resp) {
                        crate::desk_log_warn!(
                            "cloud",
                            "Safety backup Ludusavi restore processed 0 games for app {app_id} ({game_name}, snapshot={snapshot_id}, decision={decision}, files={file_count})."
                        );
                    }
                }
            }
        }

        Ok::<(), CloudError>(())
    })
    .await
    .map_err(|e| format!("Restore safety backup task failed: {e}"))?
    .map_err(String::from);
    drop(proc_lock);
    result
}

fn run_backup_game_blocking(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    opts: BackupRunOptions,
) -> Result<SyncRunResult, CloudError> {
    run_backup_game_inner(app, steam_root, settings, app_id, opts, None)
}

fn run_backup_game_inner(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    opts: BackupRunOptions,
    mut shared_index: Option<&mut RemoteCloudIndex>,
) -> Result<SyncRunResult, CloudError> {
    let mut scope = scope_from_settings(settings, opts.scope_override);
    if let Some(playtime_override) = opts.include_playtime_override {
        scope.include_playtime = playtime_override;
    }
    evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Backup,
        scope,
        false,
        crate::core::steam_process::is_game_running(steam_root, app_id),
        is_steam_running(),
    )
    .map_err(|(_, err)| err)?;

    let has_cloud = !settings.cloud_provider.trim().is_empty();
    let rclone = if has_cloud {
        let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
        Some(
            RcloneAdapter::new(
                rclone_exe,
                LocalAppPaths::cloud_rclone_config_path(),
                SystemProcessRunner,
            )
            .with_provider(&settings.cloud_provider),
        )
    } else {
        None
    };

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let staging_root = LocalAppPaths::cloud_staging_dir();
    let staging_saves = staging_root.join("saves");
    let staging_aether = staging_root.join("aether");
    fs::create_dir_all(&staging_saves)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_saves.display())))?;
    fs::create_dir_all(&staging_aether)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_aether.display())))?;

    let mut sync_state = load_or_init_state(&state_dir)?;
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let now = now_secs();
    let account_id = resolve_active_account_id(steam_root);
    let mut saves_synced = false;
    let mut artifacts_synced = false;
    let mut resolved_game_name: Option<String> = None;
    let mut resolved_save_source = SavePathSource::None;
    let mut display_game_name: Option<String> =
        resolve_display_game_name(steam_root, app_id, None, None);
    let artifact_opts = ArtifactSyncOptions {
        include_achievements: scope.include_achievements,
        include_playtime: scope.include_playtime,
        include_lua_manifests: scope.include_lua_manifests,
    };
    let collected_artifacts = collect_app_artifacts_with_steam(
        &data_root,
        Some(steam_root),
        app_id,
        account_id,
        artifact_opts,
    );
    let local_aether_sha = hash_collected_artifacts(&collected_artifacts, artifact_opts);
    let artifact_labels = describe_collected_artifacts(&collected_artifacts, artifact_opts);
    let has_local_lua = has_local_lua_for_app(steam_root, &data_root, app_id);

    if scope.include_saves {
        let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
        let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
        let base_cfg = LudusaviConfig {
            backup_path: staging_saves.clone(),
            format: LudusaviBackupFormat::Zip,
            redirects: Vec::new(),
            steam_root: Some(steam_root.to_path_buf()),
            custom_games: Vec::new(),
        };
        write_config_yaml(&ludusavi_cfg_dir, &base_cfg)?;

        let mut ludusavi =
            LudusaviAdapter::new(ludusavi_exe, ludusavi_cfg_dir.clone(), SystemProcessRunner)
                .with_skip_manifest_update(opts.skip_manifest_update);

        let custom_paths = sync_state
            .apps
            .get(&app_id)
            .map(|s| s.custom_save_paths.clone())
            .unwrap_or_default();
        let ufs_cfg = read_app_ufs_config(steam_root, app_id);
        let install_proj = SteamLibraryScanner::new(steam_root).install_projection();
        let path_env = WindowsPathEnv::from_system(
            steam_root,
            account_id.map(|id| id.to_string()),
            resolve_game_install_dir(&install_proj, app_id),
        );
        let target = resolve_save_target_with_finder(
            app_id,
            &custom_paths,
            ufs_cfg.as_ref(),
            &path_env,
            |id| ludusavi.find_by_steam_id(id),
        )?;
        resolved_save_source = target.source;
        record_save_source(&mut sync_state, app_id, target.source);
        display_game_name = resolve_display_game_name(
            steam_root,
            app_id,
            ufs_cfg.as_ref().and_then(|c| c.name.as_deref()),
            target.game_name.as_deref(),
        );

        if let Some(game_name) = target.game_name.clone() {
            resolved_game_name = Some(game_name.clone());
            if let Some(custom_game) = target.to_custom_game() {
                let mut cfg_with_custom = base_cfg;
                cfg_with_custom.custom_games = vec![custom_game];
                write_config_yaml(&ludusavi_cfg_dir, &cfg_with_custom)?;
            }
            ludusavi.set_skip_manifest_update(true);
            let backup_resp = ludusavi.backup(&game_name, false)?;
            crate::desk_log_info!(
                "cloud",
                "Ludusavi backup for app {app_id} ({game_name}): source={:?}, processed_games={}, processed_bytes={}, custom_files={:?}",
                resolved_save_source,
                backup_resp.overall.processed_games,
                backup_resp.overall.processed_bytes,
                target.custom_files
            );
            let game_staging_dir = staging_saves.join(&game_name);
            if dir_has_files(&game_staging_dir) {
                let (local_sha, local_file_count, local_total_bytes) =
                    summarize_directory_contents(&game_staging_dir)?;
                let machine_name = current_machine_name();
                let local_saves_dir = LocalAppPaths::backup_app_saves_dir(app_id);
                let existing_local = read_local_save_info(&data_root.join("backup"), app_id);
                let local_unchanged = existing_local
                    .as_ref()
                    .is_some_and(|info| info.meta.content_sha256 == local_sha);

                let meta = SaveMachineMeta {
                    app_id,
                    ludusavi_game_name: Some(game_name.clone()),
                    source_user_profile: std::env::var("USERPROFILE").unwrap_or_default(),
                    source_steam_root: steam_root.to_string_lossy().into_owned(),
                    source_account_id: account_id.map(|id| id.to_string()),
                    updated_at: now,
                    content_sha256: local_sha.clone(),
                    machine_id: sync_state.machine_id.clone(),
                    save_source: resolved_save_source,
                    custom_save_paths: target.custom_files,
                    machine_name: Some(machine_name.clone()),
                    file_count: Some(local_file_count),
                    total_bytes: Some(local_total_bytes),
                    game_name: display_game_name.clone(),
                    has_aether_artifacts: has_local_lua || local_aether_sha.is_some(),
                    aether_sha256: local_aether_sha.clone(),
                };

                // Local-First: always persist latest.zip + meta.json under AetherData/backup/<app_id>/saves/
                if !local_unchanged {
                    write_local_save_backup(&local_saves_dir, &game_staging_dir, &meta)?;
                }

                if let Some(ref rc) = rclone {
                    let remote_meta: Option<SaveMachineMeta> = if opts.force_keep_local {
                        None
                    } else if let Some(idx) = shared_index.as_deref() {
                        idx.apps.get(&app_id).cloned()
                    } else {
                        fetch_remote_index(rc, &remote_base, &staging_root)?
                            .apps
                            .remove(&app_id)
                    };

                    let local_snapshot = LocalSaveSnapshot {
                        sha256: &local_sha,
                        updated_at: now,
                        machine_id: &sync_state.machine_id,
                        machine_name: Some(&machine_name),
                        file_count: Some(local_file_count),
                        total_bytes: Some(local_total_bytes),
                    };
                    if let Some(conflict) = detect_save_conflict(
                        app_id,
                        sync_state.apps.get(&app_id),
                        &local_snapshot,
                        remote_meta.as_ref(),
                    ) {
                        record_pending_conflict(&mut sync_state, conflict.clone());
                        save_state(&state_dir, &sync_state)?;
                        return Ok(SyncRunResult {
                            app_id,
                            phase: AppSyncPhase::Conflict,
                            direction: CloudSyncDirection::Backup,
                            conflict: Some(conflict),
                            synced_at: None,
                            message: "Remote saves diverged since last sync.".to_string(),
                            saves_synced: false,
                            artifacts_synced: false,
                            save_source: resolved_save_source,
                        });
                    }

                    let remote_matches = !opts.force_keep_local
                        && remote_meta
                            .as_ref()
                            .is_some_and(|rm| rm.content_sha256 == local_sha);

                    if !remote_matches {
                        let local_zip = local_saves_dir.join(LOCAL_SAVES_ARCHIVE_NAME);
                        let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
                        rc.copy_file_with_progress(
                            &local_zip.to_string_lossy(),
                            &format!("{remote_base}/games/{app_id}/saves.zip"),
                            Some(app_id),
                            Some(&mut progress_cb),
                        )?;

                        // Always commit remote index.json BEFORE advancing the local
                        // sync checkpoint so mid-batch cancellation or crash never
                        // leaves local `base == local` against a stale remote index.
                        if let Some(idx) = shared_index.as_deref_mut() {
                            commit_shared_remote_index_entry(
                                rc,
                                &remote_base,
                                &staging_root,
                                idx,
                                meta,
                            )?;
                        } else {
                            upsert_remote_index_entry(rc, &remote_base, &staging_root, meta)?;
                        }
                    }
                }

                record_sync_checkpoint(
                    &mut sync_state,
                    app_id,
                    Some(game_name),
                    local_sha,
                    now,
                    CloudSyncDirection::Backup,
                );
                save_state(&state_dir, &sync_state)?;
                saves_synced = true;
            } else {
                crate::desk_log_info!(
                    "cloud",
                    "No local saves found for app {app_id} ({game_name}, source={:?}); skipping saves backup.",
                    resolved_save_source
                );
            }
        } else {
            crate::desk_log_info!(
                "cloud",
                "No save paths discovered for app {app_id}; syncing Aether artifacts only."
            );
        }
    }

    if let Some(ref rc) = rclone {
        let staged = stage_collected_artifacts(&collected_artifacts, &staging_aether, app_id)?;
        if staged > 0 {
            let app_stage_dir = staging_aether.join("apps").join(app_id.to_string());
            if dir_has_files(&app_stage_dir) {
                let aether_zip = staging_root.join(format!("aether_{app_id}.zip"));
                pack_dir_to_zip(&app_stage_dir, &aether_zip)?;
                let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
                rc.copy_file_with_progress(
                    &aether_zip.to_string_lossy(),
                    &format!("{remote_base}/games/{app_id}/aether.zip"),
                    Some(app_id),
                    Some(&mut progress_cb),
                )?;
                let _ = fs::remove_file(&aether_zip);
            }
            let pt_dir = staging_aether.join("playtime");
            if scope.include_playtime && dir_has_files(&pt_dir) {
                if let Ok(entries) = fs::read_dir(&pt_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() {
                            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                                rc.copy_file(
                                    &path.to_string_lossy(),
                                    &format!("{remote_base}/playtime/{name}"),
                                )?;
                            }
                        }
                    }
                }
            }
            artifacts_synced = true;
            record_aether_sha_checkpoint(&mut sync_state, app_id, local_aether_sha.clone());
            if !saves_synced {
                let artifact_meta = SaveMachineMeta {
                    app_id,
                    ludusavi_game_name: resolved_game_name.clone(),
                    source_user_profile: std::env::var("USERPROFILE").unwrap_or_default(),
                    source_steam_root: steam_root.to_string_lossy().into_owned(),
                    source_account_id: account_id.map(|id| id.to_string()),
                    updated_at: now,
                    content_sha256: String::new(),
                    machine_id: sync_state.machine_id.clone(),
                    save_source: resolved_save_source,
                    custom_save_paths: Vec::new(),
                    machine_name: Some(current_machine_name()),
                    file_count: None,
                    total_bytes: None,
                    game_name: display_game_name.clone(),
                    has_aether_artifacts: true,
                    aether_sha256: local_aether_sha,
                };
                if let Some(idx) = shared_index {
                    commit_shared_remote_index_entry(
                        rc,
                        &remote_base,
                        &staging_root,
                        idx,
                        artifact_meta,
                    )?;
                } else {
                    upsert_remote_index_entry(rc, &remote_base, &staging_root, artifact_meta)?;
                }
                record_artifact_sync_checkpoint(
                    &mut sync_state,
                    app_id,
                    display_game_name.or(resolved_game_name),
                    now,
                    CloudSyncDirection::Backup,
                );
            }
            save_state(&state_dir, &sync_state)?;
        }
    }

    let message = if has_cloud {
        format_backup_message(
            saves_synced,
            artifacts_synced,
            resolved_save_source,
            &artifact_labels,
        )
    } else if saves_synced {
        "Backed up game saves locally.".to_string()
    } else {
        "No local saves found to back up.".to_string()
    };

    Ok(SyncRunResult {
        app_id,
        phase: AppSyncPhase::Synced,
        direction: CloudSyncDirection::Backup,
        conflict: None,
        synced_at: Some(now),
        message,
        saves_synced,
        artifacts_synced,
        save_source: resolved_save_source,
    })
}

fn run_restore_game_blocking(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    allow_steam_kill: bool,
    conflict_resolution: Option<CloudConflictResolution>,
    scope_override: Option<SyncScopeFlags>,
) -> Result<SyncRunResult, CloudError> {
    run_restore_game_inner(
        app,
        steam_root,
        settings,
        app_id,
        allow_steam_kill,
        conflict_resolution,
        scope_override,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_restore_game_inner(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    allow_steam_kill: bool,
    conflict_resolution: Option<CloudConflictResolution>,
    scope_override: Option<SyncScopeFlags>,
    shared_index: Option<&RemoteCloudIndex>,
) -> Result<SyncRunResult, CloudError> {
    let scope = scope_from_settings(settings, scope_override);
    evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Restore,
        scope,
        allow_steam_kill,
        crate::core::steam_process::is_game_running(steam_root, app_id),
        is_steam_running(),
    )
    .map_err(|(_, err)| err)?;

    if (scope.include_achievements || scope.include_playtime) && allow_steam_kill {
        default_steam_gate(steam_root, true).map_err(|msg| CloudError::ProcessFailed {
            tool: "steam".to_string(),
            detail: msg,
        })?;
    }

    let has_cloud = !settings.cloud_provider.trim().is_empty();
    let rclone = if has_cloud {
        let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
        Some(
            RcloneAdapter::new(
                rclone_exe,
                LocalAppPaths::cloud_rclone_config_path(),
                SystemProcessRunner,
            )
            .with_provider(&settings.cloud_provider),
        )
    } else {
        None
    };

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let staging_root = LocalAppPaths::cloud_staging_dir();
    let staging_saves = staging_root.join("saves");
    let staging_aether = staging_root.join("aether");
    let account_id = resolve_active_account_id(steam_root);

    // Pre-restore safety snapshot under <AetherData>/backup/<app_id>/saves/safety/.
    let safety_sources = SafetySnapshotSources {
        saves_dir: staging_saves.is_dir().then(|| staging_saves.clone()),
        achievements_dir: Some(
            data_root
                .join("backup")
                .join(app_id.to_string())
                .join("achievements"),
        ),
        lua_dir: Some(
            data_root
                .join("backup")
                .join(app_id.to_string())
                .join("lua"),
        ),
        playtime_file: account_id.map(|acc| {
            data_root
                .join("backup")
                .join("playtime")
                .join(format!("UserPlaytime_{acc}.json"))
        }),
    };
    let max_safety = settings.cloud_safety_retention.clamp(1, 20) as usize;
    create_safety_snapshot_with_retention(
        &LocalAppPaths::backup_app_safety_dir(app_id),
        app_id,
        &safety_sources,
        max_safety,
    )?;

    let mut sync_state = load_or_init_state(&state_dir)?;
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let now = now_secs();
    let mut saves_synced = false;
    let mut artifacts_synced = false;
    let mut restored_save_source = SavePathSource::None;

    if let Some(res) = conflict_resolution {
        let _ = plan_conflict_resolution(&mut sync_state, app_id, res, now);
    }

    if scope.include_saves {
        let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
        let local_saves_dir = LocalAppPaths::backup_app_saves_dir(app_id);
        let local_zip_path = local_saves_dir.join(LOCAL_SAVES_ARCHIVE_NAME);

        let save_meta: Option<SaveMachineMeta> = if let Some(ref rc) = rclone {
            if let Some(idx) = shared_index {
                idx.apps.get(&app_id).cloned()
            } else {
                fetch_remote_index(rc, &remote_base, &staging_root)?
                    .apps
                    .remove(&app_id)
            }
        } else {
            read_local_save_info(&data_root.join("backup"), app_id).map(|info| info.meta)
        };

        let redirects = save_meta.as_ref().map_or_else(Vec::new, |meta| {
            build_redirects(
                meta,
                &LocalMachineContext {
                    user_profile: std::env::var("USERPROFILE").unwrap_or_default(),
                    steam_root: steam_root.to_string_lossy().into_owned(),
                    account_id: account_id.map(|id| id.to_string()),
                },
            )
        });
        let custom_games = build_restore_custom_games(save_meta.as_ref());
        let redirects_len = redirects.len();
        let custom_games_len = custom_games.len();

        let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
        let cfg = LudusaviConfig {
            backup_path: staging_saves.clone(),
            format: LudusaviBackupFormat::Zip,
            redirects,
            steam_root: Some(steam_root.to_path_buf()),
            custom_games,
        };
        write_config_yaml(&ludusavi_cfg_dir, &cfg)?;

        let ludusavi = LudusaviAdapter::new(ludusavi_exe, ludusavi_cfg_dir, SystemProcessRunner)
            .with_skip_manifest_update(true);
        let game_name = save_meta
            .as_ref()
            .and_then(|m| m.ludusavi_game_name.clone())
            .or_else(|| ludusavi.find_by_steam_id(app_id).ok().flatten());

        if let Some(meta) = &save_meta {
            restored_save_source = meta.save_source;
        }

        let has_remote_saves = save_meta
            .as_ref()
            .is_some_and(|m| !m.content_sha256.trim().is_empty());

        if let Some(name) = game_name {
            let mut archive_ready = false;
            if let Some(ref rc) = rclone {
                if save_meta.is_none() || has_remote_saves {
                    fs::create_dir_all(&local_saves_dir).map_err(|e| {
                        CloudError::Io(format!("create {}: {e}", local_saves_dir.display()))
                    })?;
                    let tmp_dl = local_saves_dir.join("latest.zip.dl");
                    let _ = fs::remove_file(&tmp_dl);
                    let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
                    match rc.copy_file_with_progress(
                        &format!("{remote_base}/games/{app_id}/saves.zip"),
                        &tmp_dl.to_string_lossy(),
                        Some(app_id),
                        Some(&mut progress_cb),
                    ) {
                        Ok(()) if tmp_dl.is_file() => {
                            if local_zip_path.exists() {
                                let _ = fs::remove_file(&local_zip_path);
                            }
                            fs::rename(&tmp_dl, &local_zip_path).map_err(|e| {
                                CloudError::Io(format!("rename downloaded saves.zip: {e}"))
                            })?;
                            if let Some(meta) = &save_meta {
                                if let Ok(meta_bytes) = serde_json::to_vec_pretty(meta) {
                                    let _ = write_atomic(
                                        &local_saves_dir.join(LOCAL_SAVES_META_NAME),
                                        &meta_bytes,
                                    );
                                }
                            }
                            archive_ready = true;
                        }
                        Ok(()) => {
                            let _ = fs::remove_file(&tmp_dl);
                        }
                        Err(CloudError::Cancelled) => {
                            let _ = fs::remove_file(&tmp_dl);
                            return Err(CloudError::Cancelled);
                        }
                        Err(CloudError::AuthExpired(detail)) => {
                            let _ = fs::remove_file(&tmp_dl);
                            return Err(CloudError::AuthExpired(detail));
                        }
                        Err(err) if has_remote_saves => {
                            let _ = fs::remove_file(&tmp_dl);
                            return Err(err);
                        }
                        Err(_) => {
                            let _ = fs::remove_file(&tmp_dl);
                            crate::desk_log_info!(
                                "cloud",
                                "No cloud saves.zip found for app {app_id} ({name}); continuing."
                            );
                        }
                    }
                } else {
                    crate::desk_log_info!(
                        "cloud",
                        "Remote index for app {app_id} ({name}) has Aether artifacts only; skipping saves.zip download."
                    );
                }
            } else if local_zip_path.is_file() {
                archive_ready = true;
            }

            if archive_ready {
                let game_staging_dir = staging_saves.join(&name);
                let _ = fs::remove_dir_all(&game_staging_dir);
                fs::create_dir_all(&game_staging_dir).map_err(|e| {
                    CloudError::Io(format!("create {}: {e}", game_staging_dir.display()))
                })?;
                unpack_zip_to_dir(&local_zip_path, &game_staging_dir)?;

                if dir_has_files(&game_staging_dir) {
                    let restore_resp = ludusavi.restore(&name, false)?;
                    let (decision, file_count) = summarize_game_entry(&restore_resp, &name);
                    crate::desk_log_info!(
                        "cloud",
                        "Ludusavi restore for app {app_id} ({name}): source={:?}, redirects={redirects_len}, custom_games={custom_games_len}, processed_games={}, processed_bytes={}, decision={decision}, files={file_count}",
                        restored_save_source,
                        restore_resp.overall.processed_games,
                        restore_resp.overall.processed_bytes
                    );
                    if ludusavi_restore_succeeded(&restore_resp) {
                        let synced_sha = save_meta
                            .as_ref()
                            .map(|m| m.content_sha256.clone())
                            .unwrap_or_else(|| {
                                hash_directory_contents(&game_staging_dir).unwrap_or_default()
                            });
                        if restored_save_source != SavePathSource::None {
                            record_save_source(&mut sync_state, app_id, restored_save_source);
                        }
                        record_sync_checkpoint(
                            &mut sync_state,
                            app_id,
                            Some(name),
                            synced_sha,
                            now,
                            CloudSyncDirection::Restore,
                        );
                        save_state(&state_dir, &sync_state)?;
                        saves_synced = true;
                    } else {
                        crate::desk_log_warn!(
                            "cloud",
                            "Ludusavi restore processed 0 games for app {app_id} ({name}, decision={decision}, files={file_count}); saves were not written to disk."
                        );
                    }
                }
            }
        } else {
            crate::desk_log_info!(
                "cloud",
                "No save metadata or Ludusavi match for app {app_id}; restoring Aether artifacts only."
            );
        }
    }

    if is_sync_cancelled() {
        return Err(CloudError::Cancelled);
    }

    if let Some(ref rc) = rclone {
        let app_stage = staging_aether.join("apps").join(app_id.to_string());
        if scope.include_lua_manifests || scope.include_achievements {
            let _ = fs::remove_dir_all(&app_stage);
            fs::create_dir_all(&app_stage)
                .map_err(|e| CloudError::Io(format!("create {}: {e}", app_stage.display())))?;
            let aether_zip = staging_root.join(format!("restore_aether_{app_id}.zip"));
            let _ = fs::remove_file(&aether_zip);
            if rc.copy_file_optional(
                &format!("{remote_base}/games/{app_id}/aether.zip"),
                &aether_zip.to_string_lossy(),
            )? {
                let _ = unpack_zip_to_dir(&aether_zip, &app_stage);
                let _ = fs::remove_file(&aether_zip);
            }

            if scope.include_lua_manifests {
                let lua_stage = app_stage.join("lua");
                let manifests_stage = app_stage.join("manifests");
                let lua_file = lua_stage.join(format!("{app_id}.lua"));
                if lua_file.is_file() {
                    let manifests: Vec<PathBuf> = fs::read_dir(&manifests_stage)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_file()
                                && p.extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|e| e.eq_ignore_ascii_case("manifest"))
                        })
                        .collect();
                    restore_lua_and_manifests(
                        steam_root, &data_root, app_id, &lua_file, &manifests,
                    )?;
                    artifacts_synced = true;
                }
            }

            if scope.include_achievements {
                if let Some(target_acc) = account_id {
                    let ach_stage = app_stage.join("achievements");
                    if let Ok(entries) = fs::read_dir(&ach_stage) {
                        for entry in entries.flatten() {
                            let path = entry.path();
                            if path
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                            {
                                restore_achievements_monotone(
                                    steam_root,
                                    &data_root,
                                    app_id,
                                    target_acc,
                                    &path,
                                    allow_steam_kill,
                                    default_steam_gate,
                                )?;
                                artifacts_synced = true;
                                break;
                            }
                        }
                    }
                }
            }
        }

        if is_sync_cancelled() {
            return Err(CloudError::Cancelled);
        }

        if scope.include_playtime {
            if let Some(target_acc) = account_id {
                let pt_stage = staging_aether.join("playtime");
                let _ = fs::remove_dir_all(&pt_stage);
                fs::create_dir_all(&pt_stage)
                    .map_err(|e| CloudError::Io(format!("create {}: {e}", pt_stage.display())))?;
                let pt_file = pt_stage.join(format!("UserPlaytime_{target_acc}.json"));
                if rc.copy_file_optional(
                    &format!("{remote_base}/playtime/UserPlaytime_{target_acc}.json"),
                    &pt_file.to_string_lossy(),
                )? && pt_file.is_file()
                {
                    restore_playtime_monotone(
                        steam_root,
                        &data_root,
                        target_acc,
                        &pt_file,
                        is_steam_running,
                    )?;
                    artifacts_synced = true;
                }
            }
        }
    }

    if artifacts_synced {
        let post_restore_opts = ArtifactSyncOptions {
            include_achievements: scope.include_achievements,
            include_playtime: false,
            include_lua_manifests: scope.include_lua_manifests,
        };
        let post_restore_collected = collect_app_artifacts_with_steam(
            &data_root,
            Some(steam_root),
            app_id,
            account_id,
            post_restore_opts,
        );
        let restored_aether_sha =
            hash_collected_artifacts(&post_restore_collected, post_restore_opts);
        record_aether_sha_checkpoint(&mut sync_state, app_id, restored_aether_sha);
        if !saves_synced {
            record_artifact_sync_checkpoint(
                &mut sync_state,
                app_id,
                None,
                now,
                CloudSyncDirection::Restore,
            );
        }
        save_state(&state_dir, &sync_state)?;
    }

    Ok(SyncRunResult {
        app_id,
        phase: AppSyncPhase::Synced,
        direction: CloudSyncDirection::Restore,
        conflict: None,
        synced_at: Some(now),
        message: format_restore_message(saves_synced, artifacts_synced),
        saves_synced,
        artifacts_synced,
        save_source: restored_save_source,
    })
}

fn select_safety_restore_game_name(
    restored_games: &[String],
    state_game_name: Option<&str>,
) -> Option<String> {
    if let Some(known) = state_game_name {
        if restored_games.iter().any(|g| g == known) {
            return Some(known.to_string());
        }
    }
    if restored_games.len() == 1 {
        return restored_games.first().cloned();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::state::CloudSyncState;
    use tempfile::TempDir;

    #[test]
    fn set_custom_save_paths_deduplicates_normalizes_and_resets_source_on_clear() {
        let mut state = CloudSyncState::default();

        let saved = set_custom_save_paths_in_state(
            &mut state,
            3618390,
            &[
                r"  C:\Users\Alice\Saves\  ".to_string(),
                r"c:/users/alice/saves".to_string(),
                "".to_string(),
                r"D:\Extra\Slots".to_string(),
            ],
        );
        assert_eq!(saved, vec!["C:/Users/Alice/Saves", "D:/Extra/Slots"]);
        assert_eq!(
            state.apps[&3618390].save_source,
            Some(SavePathSource::Custom)
        );

        // Clearing custom paths returns save_source to None so automatic fallback resumes.
        let cleared = set_custom_save_paths_in_state(&mut state, 3618390, &[]);
        assert!(cleared.is_empty());
        assert_eq!(state.apps[&3618390].save_source, None);
    }

    #[test]
    fn build_backup_game_entries_combines_lua_and_state_and_sorts_by_name() {
        let steam = TempDir::new().unwrap();
        let data = TempDir::new().unwrap();
        let plugin_dir = steam.path().join("config").join("stplug-in");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("3618390.lua"),
            "-- Gamblers Table\naddappid(3618390)\n",
        )
        .unwrap();
        fs::write(plugin_dir.join("620.lua"), "addappid(620)\n").unwrap();

        let ach_dir = data.path().join("backup").join("620").join("achievements");
        fs::create_dir_all(&ach_dir).unwrap();
        fs::write(ach_dir.join("620.json"), b"{}").unwrap();

        let mut state = CloudSyncState::default();
        state.apps.insert(
            620,
            AppCloudState {
                app_id: 620,
                ludusavi_game_name: Some("Portal 2".to_string()),
                last_synced_at: Some(1_700_000_000),
                last_direction: Some(CloudSyncDirection::Backup),
                ..Default::default()
            },
        );
        set_custom_save_paths_in_state(
            &mut state,
            3618390,
            &[r"C:\Users\Alice\AppData\LocalLow\Studio\Gamblers Table".to_string()],
        );

        let entries = build_backup_game_entries(steam.path(), data.path(), &state);
        assert_eq!(entries.len(), 2);

        // Sorted alphabetically: "Gamblers Table" before "Portal 2".
        assert_eq!(entries[0].app_id, 3618390);
        assert_eq!(entries[0].name, "Gamblers Table");
        assert_eq!(entries[0].save_source, SavePathSource::Custom);
        assert_eq!(
            entries[0].custom_save_paths,
            vec!["C:/Users/Alice/AppData/LocalLow/Studio/Gamblers Table"]
        );
        assert!(entries[0].has_local_lua);
        assert!(!entries[0].has_local_achievements);

        assert_eq!(entries[1].app_id, 620);
        assert_eq!(entries[1].name, "Portal 2");
        assert_eq!(entries[1].save_source, SavePathSource::Ludusavi);
        assert_eq!(entries[1].last_synced_at, Some(1_700_000_000));
        assert!(entries[1].has_local_lua);
        assert!(entries[1].has_local_achievements);
    }

    #[test]
    fn ludusavi_restore_succeeded_requires_processed_games() {
        use crate::cloud::ludusavi::{LudusaviApiResponse, LudusaviGameEntry, LudusaviOverall};

        let noop = LudusaviApiResponse {
            overall: LudusaviOverall {
                total_games: 1,
                processed_games: 0,
                processed_bytes: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!ludusavi_restore_succeeded(&noop));
        assert_eq!(
            summarize_game_entry(&noop, "Portal 2"),
            ("none".to_string(), 0)
        );

        let mut ok_resp = LudusaviApiResponse {
            overall: LudusaviOverall {
                total_games: 1,
                processed_games: 1,
                processed_bytes: 2048,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut files = std::collections::HashMap::new();
        files.insert("save1.sav".to_string(), serde_json::json!({}));
        ok_resp.games.insert(
            "Portal 2".to_string(),
            LudusaviGameEntry {
                decision: Some("Processed".to_string()),
                files,
                ..Default::default()
            },
        );
        assert!(ludusavi_restore_succeeded(&ok_resp));
        assert_eq!(
            summarize_game_entry(&ok_resp, "Portal 2"),
            ("Processed".to_string(), 1)
        );
    }

    #[test]
    fn select_safety_restore_game_name_prefers_state_match_or_singleton() {
        let games = vec!["Game A".to_string(), "Portal 2".to_string()];
        assert_eq!(
            select_safety_restore_game_name(&games, Some("Portal 2")).as_deref(),
            Some("Portal 2")
        );
        assert_eq!(select_safety_restore_game_name(&games, Some("Other")), None);
        assert_eq!(
            select_safety_restore_game_name(&["Portal 2".to_string()], None).as_deref(),
            Some("Portal 2")
        );
    }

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
