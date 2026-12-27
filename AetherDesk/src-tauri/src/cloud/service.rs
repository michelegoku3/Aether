//! Cloud Saves domain orchestration, locks, and backup/restore workflows.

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
use crate::cloud::catalog::{
    build_backup_game_entries, has_local_lua_for_app, resolve_active_account_id,
    resolve_display_game_name, resolve_game_install_dir, set_custom_save_paths_in_state,
    BackupGameEntry,
};
use crate::cloud::engine::{
    build_restore_custom_games, classify_remote_status, decide_smart_sync, detect_save_conflict,
    dir_has_files, evaluate_sync_guards, format_backup_message, format_restore_message,
    hash_directory_contents, plan_conflict_resolution, record_aether_sha_checkpoint,
    record_artifact_sync_checkpoint, record_pending_conflict, record_save_source,
    record_sync_checkpoint, summarize_directory_contents, LocalSaveSnapshot, RemoteStatusContext,
    SyncRunResult, SyncScopeFlags, CLOUD_CONFIG_LOCK, PLAYTIME_GLOBAL_LOCK,
};
use crate::cloud::folder_utils::{open_save_folder_in_explorer, pick_openable_save_folder};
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
    resolve_save_target_fast, resolve_save_target_with_finder, WindowsPathEnv,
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
use crate::steam::appinfo::read_app_ufs_config;
use crate::steam::library::SteamLibraryScanner;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::Emitter;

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

pub(crate) fn build_status_snapshot(app: &tauri::AppHandle) -> Result<CloudStatusSnapshot, String> {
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

pub(crate) fn require_tool_ready(id: ExternalToolId) -> Result<PathBuf, CloudError> {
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

pub(crate) fn get_status(app: &tauri::AppHandle) -> Result<CloudStatusSnapshot, String> {
    build_status_snapshot(app)
}

pub(crate) async fn configure_provider(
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

pub(crate) fn cancel_auth() -> bool {
    let cancelled = cancel_active_oauth();
    crate::desk_log_info!("cloud", "cloud_cancel_auth requested (killed={cancelled})");
    cancelled
}

pub(crate) fn cancel_sync() -> bool {
    let cancelled = cancel_active_sync_process();
    crate::desk_log_info!("cloud", "cloud_cancel_sync requested (killed={cancelled})");
    cancelled
}

pub(crate) async fn test_connection(app: tauri::AppHandle) -> Result<bool, String> {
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

pub(crate) async fn disconnect_provider(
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
    get_status(&app)
}

pub(crate) fn open_backup_root() -> Result<(), String> {
    let root = LocalAppPaths::backup_root();
    fs::create_dir_all(&root)
        .map_err(|e| format!("Failed to create backup folder {}: {e}", root.display()))?;
    open_save_folder_in_explorer(&root)
}

pub(crate) async fn export_backup_archive(
    dst_path: PathBuf,
) -> Result<BackupArchiveReport, String> {
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let backup_root = LocalAppPaths::backup_root();

    tauri::async_runtime::spawn_blocking(move || {
        fs::create_dir_all(&backup_root)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", backup_root.display())))?;
        export_backup_root_to_zip(&backup_root, &dst_path)
    })
    .await
    .map_err(|e| format!("Backup export task failed: {e}"))?
    .map_err(String::from)
}

pub(crate) async fn import_backup_archive(
    app: &tauri::AppHandle,
    src_path: PathBuf,
) -> Result<BackupArchiveReport, String> {
    let settings = SettingsManager::new(app).load();
    let max_safety = settings.cloud_safety_retention.clamp(1, 20) as usize;
    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let backup_root = LocalAppPaths::backup_root();

    tauri::async_runtime::spawn_blocking(move || {
        import_backup_archive_into_root(&src_path, &backup_root, max_safety)
    })
    .await
    .map_err(|e| format!("Backup import task failed: {e}"))?
    .map_err(String::from)
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BackupRunOptions {
    pub(crate) force_keep_local: bool,
    pub(crate) skip_manifest_update: bool,
    pub(crate) include_playtime_override: Option<bool>,
    pub(crate) scope_override: Option<SyncScopeFlags>,
    pub(crate) skip_sync_guards: bool,
}

fn build_optional_rclone(
    settings: &crate::core::settings::AppSettings,
) -> Result<Option<RcloneAdapter<SystemProcessRunner>>, CloudError> {
    if settings.cloud_provider.trim().is_empty() {
        return Ok(None);
    }
    let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
    Ok(Some(
        RcloneAdapter::new(
            rclone_exe,
            LocalAppPaths::cloud_rclone_config_path(),
            SystemProcessRunner,
        )
        .with_provider(&settings.cloud_provider),
    ))
}

fn prepare_staging_dirs() -> Result<(PathBuf, PathBuf, PathBuf), CloudError> {
    let staging_root = LocalAppPaths::cloud_staging_dir();
    let staging_saves = staging_root.join("saves");
    let staging_aether = staging_root.join("aether");
    fs::create_dir_all(&staging_saves)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_saves.display())))?;
    fs::create_dir_all(&staging_aether)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_aether.display())))?;
    Ok((staging_root, staging_saves, staging_aether))
}

fn fetch_optional_remote_meta(
    rclone: &RcloneAdapter<SystemProcessRunner>,
    remote_base: &str,
    staging_root: &Path,
    app_id: u32,
    shared_index: Option<&RemoteCloudIndex>,
) -> Result<Option<SaveMachineMeta>, CloudError> {
    if let Some(idx) = shared_index {
        Ok(idx.apps.get(&app_id).cloned())
    } else {
        Ok(fetch_remote_index(rclone, remote_base, staging_root)?
            .apps
            .remove(&app_id))
    }
}

fn upload_playtime_files(
    rclone: &RcloneAdapter<SystemProcessRunner>,
    remote_base: &str,
    staging_aether: &Path,
) -> Result<(), CloudError> {
    let pt_dir = staging_aether.join("playtime");
    if dir_has_files(&pt_dir) {
        if let Ok(entries) = fs::read_dir(&pt_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        rclone.copy_file(
                            &path.to_string_lossy(),
                            &format!("{remote_base}/playtime/{name}"),
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn failed_sync_result(
    app_id: u32,
    direction: CloudSyncDirection,
    message: String,
) -> SyncRunResult {
    SyncRunResult {
        app_id,
        phase: AppSyncPhase::Failed,
        direction,
        conflict: None,
        synced_at: None,
        message,
        saves_synced: false,
        artifacts_synced: false,
        save_source: SavePathSource::None,
    }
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

pub(crate) async fn backup_game(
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

pub(crate) async fn restore_game(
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

pub(crate) async fn sync_all(app: tauri::AppHandle) -> Result<Vec<SyncRunResult>, String> {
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

pub(crate) async fn fetch_remote_status(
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

pub(crate) async fn smart_sync_game(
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

// Smart-sync decision matrix combines orthogonal presence and scope flags.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
fn adjust_smart_sync_decision(
    mut decision: SmartSyncDecision,
    has_local_lua: bool,
    has_remote_meta: bool,
    has_local_summary: bool,
    include_lua_manifests: bool,
    artifacts_enabled: bool,
    local_aether_sha: Option<&str>,
    remote_aether_sha: Option<&str>,
    last_synced_aether: Option<&str>,
) -> SmartSyncDecision {
    // Cloud-only games (no local .lua yet) must restore from the cloud even when
    // the remote entry only contains Aether artifacts (empty save SHA) or when
    // saves already match.
    if !has_local_lua
        && has_remote_meta
        && ((decision == SmartSyncDecision::Backup && !has_local_summary)
            || (decision == SmartSyncDecision::UpToDate && include_lua_manifests))
    {
        decision = SmartSyncDecision::Restore;
    } else if decision == SmartSyncDecision::UpToDate
        && artifacts_enabled
        && local_aether_sha != remote_aether_sha
    {
        if remote_aether_sha.is_some()
            && (local_aether_sha.is_none() || last_synced_aether == local_aether_sha)
        {
            decision = SmartSyncDecision::Restore;
        } else if local_aether_sha.is_some() {
            decision = SmartSyncDecision::Backup;
        }
    }
    decision
}

fn build_smart_sync_conflict(
    app_id: u32,
    now: u64,
    machine_id: &str,
    local_summary: (String, u64, u64),
    remote: SaveMachineMeta,
) -> CloudConflictInfo {
    let (local_sha, local_file_count, local_total_bytes) = local_summary;
    CloudConflictInfo {
        app_id,
        local_sha256: local_sha,
        local_updated_at: now,
        local_machine_id: machine_id.to_string(),
        remote_sha256: remote.content_sha256,
        remote_updated_at: remote.updated_at,
        remote_machine_id: remote.machine_id,
        local_machine_name: Some(current_machine_name()),
        local_file_count: Some(local_file_count),
        local_total_bytes: Some(local_total_bytes),
        remote_machine_name: remote.machine_name,
        remote_file_count: remote.file_count,
        remote_total_bytes: remote.total_bytes,
    }
}

// End-to-end smart-sync orchestration stays together to preserve lock ordering.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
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
        let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
        let remote_meta = if let Some(idx) = shared_index.as_deref() {
            idx.apps.get(&app_id).cloned()
        } else {
            let rclone =
                build_optional_rclone(settings)?.expect("has_cloud checked before building rclone");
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
    let rclone =
        build_optional_rclone(settings)?.expect("has_cloud checked before building rclone");

    let state_dir = LocalAppPaths::state_dir();
    let staging_root = LocalAppPaths::cloud_staging_dir();
    let staging_saves = staging_root.join("saves");
    fs::create_dir_all(&staging_saves)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_saves.display())))?;

    let mut sync_state = load_or_init_state(&state_dir)?;
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let now = now_secs();
    let account_id = resolve_active_account_id(steam_root);
    let remote_meta = fetch_optional_remote_meta(
        &rclone,
        &remote_base,
        &staging_root,
        app_id,
        shared_index.as_deref(),
    )?;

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

    let raw_decision = decide_smart_sync(
        remote_meta.as_ref().map(|m| m.content_sha256.as_str()),
        local_summary.as_ref().map(|(sha, _, _)| sha.as_str()),
        last_synced_sha,
    );
    let decision = adjust_smart_sync_decision(
        raw_decision,
        has_local_lua,
        remote_meta.is_some(),
        local_summary.is_some(),
        scope.include_lua_manifests,
        artifacts_enabled,
        local_aether_sha.as_deref(),
        remote_aether_sha,
        last_synced_aether,
    );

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
            let local = local_summary.expect("Conflict decision requires local saves");
            let conflict =
                build_smart_sync_conflict(app_id, now, &sync_state.machine_id, local, remote);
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

fn collect_sync_all_app_ids(
    app_ids: &[u32],
    has_cloud: bool,
    remote_index: &RemoteCloudIndex,
) -> Vec<u32> {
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
    merged_ids
}

#[allow(clippy::too_many_arguments)]
fn handle_sync_all_steam_running_fallback(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    has_cloud: bool,
    msg: &str,
    remote_index: &RemoteCloudIndex,
) -> (SyncRunResult, bool) {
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
            Some(remote_index),
        ) {
            Ok(res) => (res, true),
            Err(err) => (
                failed_sync_result(app_id, CloudSyncDirection::Restore, err.to_string()),
                false,
            ),
        }
    } else {
        (
            failed_sync_result(
                app_id,
                CloudSyncDirection::Restore,
                format!("STEAM_RUNNING:{msg}"),
            ),
            false,
        )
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
    let rclone = build_optional_rclone(settings)?;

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

    let merged_ids = collect_sync_all_app_ids(app_ids, has_cloud, &remote_index);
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
                results.push(failed_sync_result(
                    app_id,
                    CloudSyncDirection::Backup,
                    format!("Game {app_id} is busy: {err}"),
                ));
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
                let (res, synced) = handle_sync_all_steam_running_fallback(
                    app,
                    steam_root,
                    settings,
                    app_id,
                    has_cloud,
                    &msg,
                    &remote_index,
                );
                if synced {
                    synced_count += 1;
                } else {
                    failed_count += 1;
                }
                results.push(res);
            }
            Err(err) => {
                failed_count += 1;
                let clean = sanitize_rclone_output(&err.to_string());
                crate::desk_log_warn!("cloud", "Sync-all failed for app {app_id}: {clean}");
                results.push(failed_sync_result(
                    app_id,
                    CloudSyncDirection::Backup,
                    err.to_string(),
                ));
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

pub(crate) async fn list_backup_games(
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

pub(crate) async fn set_game_excluded(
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

pub(crate) async fn set_custom_save_paths(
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

pub(crate) async fn open_save_folder(app: tauri::AppHandle, app_id: u32) -> Result<(), String> {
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

pub(crate) fn list_safety_backups(app_id: u32) -> Result<Vec<SafetyBackupInfo>, String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    Ok(list_safety_snapshots(
        &LocalAppPaths::backup_app_safety_dir(app_id),
        app_id,
    ))
}

pub(crate) async fn restore_safety_backup(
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

struct BackupSavesOutcome {
    saves_synced: bool,
    resolved_game_name: Option<String>,
    resolved_save_source: SavePathSource,
    display_game_name: Option<String>,
    conflict_result: Option<SyncRunResult>,
}

struct BackupRunPaths<'a> {
    steam_root: &'a Path,
    data_root: &'a Path,
    state_dir: &'a Path,
    staging_root: &'a Path,
    staging_saves: &'a Path,
    staging_aether: &'a Path,
    remote_base: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn sync_backup_saves<'f>(
    paths: &BackupRunPaths<'_>,
    rclone: Option<&RcloneAdapter<SystemProcessRunner>>,
    sync_state: &mut crate::cloud::state::CloudSyncState,
    app_id: u32,
    account_id: Option<u32>,
    now: u64,
    opts: BackupRunOptions,
    has_local_lua: bool,
    local_aether_sha: Option<&str>,
    initial_display_name: Option<String>,
    shared_index: Option<&mut RemoteCloudIndex>,
    on_progress: Option<&mut (dyn FnMut(CloudTransferProgress) + 'f)>,
) -> Result<BackupSavesOutcome, CloudError> {
    let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
    let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
    let base_cfg = LudusaviConfig {
        backup_path: paths.staging_saves.to_path_buf(),
        format: LudusaviBackupFormat::Zip,
        redirects: Vec::new(),
        steam_root: Some(paths.steam_root.to_path_buf()),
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
    let ufs_cfg = read_app_ufs_config(paths.steam_root, app_id);
    let install_proj = SteamLibraryScanner::new(paths.steam_root).install_projection();
    let path_env = WindowsPathEnv::from_system(
        paths.steam_root,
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
    record_save_source(sync_state, app_id, target.source);
    let display_game_name = resolve_display_game_name(
        paths.steam_root,
        app_id,
        ufs_cfg.as_ref().and_then(|c| c.name.as_deref()),
        target.game_name.as_deref(),
    )
    .or(initial_display_name);

    let Some(game_name) = target.game_name.clone() else {
        crate::desk_log_info!(
            "cloud",
            "No save paths discovered for app {app_id}; syncing Aether artifacts only."
        );
        return Ok(BackupSavesOutcome {
            saves_synced: false,
            resolved_game_name: None,
            resolved_save_source,
            display_game_name,
            conflict_result: None,
        });
    };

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
    let game_staging_dir = paths.staging_saves.join(&game_name);
    if !dir_has_files(&game_staging_dir) {
        crate::desk_log_info!(
            "cloud",
            "No local saves found for app {app_id} ({game_name}, source={:?}); skipping saves backup.",
            resolved_save_source
        );
        return Ok(BackupSavesOutcome {
            saves_synced: false,
            resolved_game_name: Some(game_name),
            resolved_save_source,
            display_game_name,
            conflict_result: None,
        });
    }

    let (local_sha, local_file_count, local_total_bytes) =
        summarize_directory_contents(&game_staging_dir)?;
    let machine_name = current_machine_name();
    let local_saves_dir = LocalAppPaths::backup_app_saves_dir(app_id);
    let existing_local = read_local_save_info(&paths.data_root.join("backup"), app_id);
    let local_unchanged = existing_local
        .as_ref()
        .is_some_and(|info| info.meta.content_sha256 == local_sha);

    let meta = SaveMachineMeta {
        app_id,
        ludusavi_game_name: Some(game_name.clone()),
        source_user_profile: std::env::var("USERPROFILE").unwrap_or_default(),
        source_steam_root: paths.steam_root.to_string_lossy().into_owned(),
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
        aether_sha256: local_aether_sha.map(str::to_string),
    };

    // Local-First: always persist latest.zip + meta.json under AetherData/backup/<app_id>/saves/
    if !local_unchanged {
        write_local_save_backup(&local_saves_dir, &game_staging_dir, &meta)?;
    }

    if let Some(rc) = rclone {
        let remote_meta = if opts.force_keep_local {
            None
        } else {
            fetch_optional_remote_meta(
                rc,
                paths.remote_base,
                paths.staging_root,
                app_id,
                shared_index.as_deref(),
            )?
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
            record_pending_conflict(sync_state, conflict.clone());
            save_state(paths.state_dir, sync_state)?;
            return Ok(BackupSavesOutcome {
                saves_synced: false,
                resolved_game_name: Some(game_name),
                resolved_save_source,
                display_game_name,
                conflict_result: Some(SyncRunResult {
                    app_id,
                    phase: AppSyncPhase::Conflict,
                    direction: CloudSyncDirection::Backup,
                    conflict: Some(conflict),
                    synced_at: None,
                    message: "Remote saves diverged since last sync.".to_string(),
                    saves_synced: false,
                    artifacts_synced: false,
                    save_source: resolved_save_source,
                }),
            });
        }

        let remote_matches = !opts.force_keep_local
            && remote_meta
                .as_ref()
                .is_some_and(|rm| rm.content_sha256 == local_sha);

        if !remote_matches {
            let local_zip = local_saves_dir.join(LOCAL_SAVES_ARCHIVE_NAME);
            rc.copy_file_with_progress(
                &local_zip.to_string_lossy(),
                &format!("{}/games/{app_id}/saves.zip", paths.remote_base),
                Some(app_id),
                on_progress.map(|cb| cb as &mut dyn FnMut(CloudTransferProgress)),
            )?;

            // Always commit remote index.json BEFORE advancing the local
            // sync checkpoint so mid-batch cancellation or crash never
            // leaves local `base == local` against a stale remote index.
            if let Some(idx) = shared_index {
                commit_shared_remote_index_entry(
                    rc,
                    paths.remote_base,
                    paths.staging_root,
                    idx,
                    meta,
                )?;
            } else {
                upsert_remote_index_entry(rc, paths.remote_base, paths.staging_root, meta)?;
            }
        }
    }

    record_sync_checkpoint(
        sync_state,
        app_id,
        Some(game_name.clone()),
        local_sha,
        now,
        CloudSyncDirection::Backup,
    );
    save_state(paths.state_dir, sync_state)?;

    Ok(BackupSavesOutcome {
        saves_synced: true,
        resolved_game_name: Some(game_name),
        resolved_save_source,
        display_game_name,
        conflict_result: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn sync_backup_artifacts<'f>(
    paths: &BackupRunPaths<'_>,
    rclone: &RcloneAdapter<SystemProcessRunner>,
    sync_state: &mut crate::cloud::state::CloudSyncState,
    app_id: u32,
    account_id: Option<u32>,
    now: u64,
    include_playtime: bool,
    collected_artifacts: &crate::cloud::artifacts::CollectedArtifacts,
    local_aether_sha: Option<String>,
    saves_synced: bool,
    resolved_save_source: SavePathSource,
    resolved_game_name: Option<String>,
    display_game_name: Option<String>,
    shared_index: Option<&mut RemoteCloudIndex>,
    on_progress: Option<&mut (dyn FnMut(CloudTransferProgress) + 'f)>,
) -> Result<bool, CloudError> {
    let staged = stage_collected_artifacts(collected_artifacts, paths.staging_aether, app_id)?;
    if staged == 0 {
        return Ok(false);
    }
    let app_stage_dir = paths.staging_aether.join("apps").join(app_id.to_string());
    if dir_has_files(&app_stage_dir) {
        let aether_zip = paths.staging_root.join(format!("aether_{app_id}.zip"));
        pack_dir_to_zip(&app_stage_dir, &aether_zip)?;
        rclone.copy_file_with_progress(
            &aether_zip.to_string_lossy(),
            &format!("{}/games/{app_id}/aether.zip", paths.remote_base),
            Some(app_id),
            on_progress.map(|cb| cb as &mut dyn FnMut(CloudTransferProgress)),
        )?;
        let _ = fs::remove_file(&aether_zip);
    }
    if include_playtime {
        upload_playtime_files(rclone, paths.remote_base, paths.staging_aether)?;
    }
    record_aether_sha_checkpoint(sync_state, app_id, local_aether_sha.clone());
    if !saves_synced {
        let artifact_meta = SaveMachineMeta {
            app_id,
            ludusavi_game_name: resolved_game_name.clone(),
            source_user_profile: std::env::var("USERPROFILE").unwrap_or_default(),
            source_steam_root: paths.steam_root.to_string_lossy().into_owned(),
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
                rclone,
                paths.remote_base,
                paths.staging_root,
                idx,
                artifact_meta,
            )?;
        } else {
            upsert_remote_index_entry(
                rclone,
                paths.remote_base,
                paths.staging_root,
                artifact_meta,
            )?;
        }
        record_artifact_sync_checkpoint(
            sync_state,
            app_id,
            display_game_name.or(resolved_game_name),
            now,
            CloudSyncDirection::Backup,
        );
    }
    save_state(paths.state_dir, sync_state)?;
    Ok(true)
}

fn run_backup_game_inner(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    opts: BackupRunOptions,
    shared_index: Option<&mut RemoteCloudIndex>,
) -> Result<SyncRunResult, CloudError> {
    let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
    run_backup_game_core(
        steam_root,
        settings,
        app_id,
        opts,
        shared_index,
        Some(&mut progress_cb),
    )
}

pub(crate) fn run_backup_game_core(
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    opts: BackupRunOptions,
    mut shared_index: Option<&mut RemoteCloudIndex>,
    mut on_progress: Option<&mut dyn FnMut(CloudTransferProgress)>,
) -> Result<SyncRunResult, CloudError> {
    let mut scope = scope_from_settings(settings, opts.scope_override);
    if let Some(playtime_override) = opts.include_playtime_override {
        scope.include_playtime = playtime_override;
    }
    if !opts.skip_sync_guards {
        evaluate_sync_guards(
            app_id,
            CloudSyncDirection::Backup,
            scope,
            false,
            crate::core::steam_process::is_game_running(steam_root, app_id),
            is_steam_running(),
        )
        .map_err(|(_, err)| err)?;
    }

    let has_cloud = !settings.cloud_provider.trim().is_empty();
    let rclone = build_optional_rclone(settings)?;

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let (staging_root, staging_saves, staging_aether) = prepare_staging_dirs()?;
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let paths = BackupRunPaths {
        steam_root,
        data_root: &data_root,
        state_dir: &state_dir,
        staging_root: &staging_root,
        staging_saves: &staging_saves,
        staging_aether: &staging_aether,
        remote_base: &remote_base,
    };

    let mut sync_state = load_or_init_state(&state_dir)?;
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
        let outcome = sync_backup_saves(
            &paths,
            rclone.as_ref(),
            &mut sync_state,
            app_id,
            account_id,
            now,
            opts,
            has_local_lua,
            local_aether_sha.as_deref(),
            display_game_name.clone(),
            shared_index.as_deref_mut(),
            on_progress.as_deref_mut(),
        )?;
        if let Some(conflict) = outcome.conflict_result {
            return Ok(conflict);
        }
        saves_synced = outcome.saves_synced;
        resolved_game_name = outcome.resolved_game_name;
        resolved_save_source = outcome.resolved_save_source;
        display_game_name = outcome.display_game_name;
    }

    if let Some(ref rc) = rclone {
        artifacts_synced = sync_backup_artifacts(
            &paths,
            rc,
            &mut sync_state,
            app_id,
            account_id,
            now,
            scope.include_playtime,
            &collected_artifacts,
            local_aether_sha,
            saves_synced,
            resolved_save_source,
            resolved_game_name,
            display_game_name,
            shared_index,
            on_progress,
        )?;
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

fn create_restore_safety_snapshot(
    data_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    account_id: Option<u32>,
    staging_saves: &Path,
) -> Result<(), CloudError> {
    // Pre-restore safety snapshot under <AetherData>/backup/<app_id>/saves/safety/.
    let safety_sources = SafetySnapshotSources {
        saves_dir: staging_saves.is_dir().then(|| staging_saves.to_path_buf()),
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
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn download_remote_saves_archive(
    app: &tauri::AppHandle,
    rclone: &RcloneAdapter<SystemProcessRunner>,
    remote_base: &str,
    app_id: u32,
    name: &str,
    local_saves_dir: &Path,
    local_zip_path: &Path,
    save_meta: Option<&SaveMachineMeta>,
    has_remote_saves: bool,
) -> Result<bool, CloudError> {
    if save_meta.is_some() && !has_remote_saves {
        crate::desk_log_info!(
            "cloud",
            "Remote index for app {app_id} ({name}) has Aether artifacts only; skipping saves.zip download."
        );
        return Ok(false);
    }
    fs::create_dir_all(local_saves_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", local_saves_dir.display())))?;
    let tmp_dl = local_saves_dir.join("latest.zip.dl");
    let _ = fs::remove_file(&tmp_dl);
    let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
    match rclone.copy_file_with_progress(
        &format!("{remote_base}/games/{app_id}/saves.zip"),
        &tmp_dl.to_string_lossy(),
        Some(app_id),
        Some(&mut progress_cb),
    ) {
        Ok(()) if tmp_dl.is_file() => {
            if local_zip_path.exists() {
                let _ = fs::remove_file(local_zip_path);
            }
            fs::rename(&tmp_dl, local_zip_path)
                .map_err(|e| CloudError::Io(format!("rename downloaded saves.zip: {e}")))?;
            if let Some(meta) = save_meta {
                if let Ok(meta_bytes) = serde_json::to_vec_pretty(meta) {
                    let _ = write_atomic(&local_saves_dir.join(LOCAL_SAVES_META_NAME), &meta_bytes);
                }
            }
            Ok(true)
        }
        Ok(()) => {
            let _ = fs::remove_file(&tmp_dl);
            Ok(false)
        }
        Err(CloudError::Cancelled) => {
            let _ = fs::remove_file(&tmp_dl);
            Err(CloudError::Cancelled)
        }
        Err(CloudError::AuthExpired(detail)) => {
            let _ = fs::remove_file(&tmp_dl);
            Err(CloudError::AuthExpired(detail))
        }
        Err(err) if has_remote_saves => {
            let _ = fs::remove_file(&tmp_dl);
            Err(err)
        }
        Err(_) => {
            let _ = fs::remove_file(&tmp_dl);
            crate::desk_log_info!(
                "cloud",
                "No cloud saves.zip found for app {app_id} ({name}); continuing."
            );
            Ok(false)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_saves_stage(
    app: &tauri::AppHandle,
    steam_root: &Path,
    data_root: &Path,
    state_dir: &Path,
    staging_root: &Path,
    staging_saves: &Path,
    remote_base: &str,
    rclone: Option<&RcloneAdapter<SystemProcessRunner>>,
    sync_state: &mut crate::cloud::state::CloudSyncState,
    app_id: u32,
    account_id: Option<u32>,
    now: u64,
    shared_index: Option<&RemoteCloudIndex>,
) -> Result<(bool, SavePathSource), CloudError> {
    let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
    let local_saves_dir = LocalAppPaths::backup_app_saves_dir(app_id);
    let local_zip_path = local_saves_dir.join(LOCAL_SAVES_ARCHIVE_NAME);

    let save_meta: Option<SaveMachineMeta> = if let Some(rc) = rclone {
        fetch_optional_remote_meta(rc, remote_base, staging_root, app_id, shared_index)?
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
        backup_path: staging_saves.to_path_buf(),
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
    let restored_save_source = save_meta
        .as_ref()
        .map_or(SavePathSource::None, |meta| meta.save_source);
    let has_remote_saves = save_meta
        .as_ref()
        .is_some_and(|m| !m.content_sha256.trim().is_empty());

    let Some(name) = game_name else {
        crate::desk_log_info!(
            "cloud",
            "No save metadata or Ludusavi match for app {app_id}; restoring Aether artifacts only."
        );
        return Ok((false, restored_save_source));
    };

    let archive_ready = if let Some(rc) = rclone {
        download_remote_saves_archive(
            app,
            rc,
            remote_base,
            app_id,
            &name,
            &local_saves_dir,
            &local_zip_path,
            save_meta.as_ref(),
            has_remote_saves,
        )?
    } else {
        local_zip_path.is_file()
    };

    if !archive_ready {
        return Ok((false, restored_save_source));
    }

    let game_staging_dir = staging_saves.join(&name);
    let _ = fs::remove_dir_all(&game_staging_dir);
    fs::create_dir_all(&game_staging_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", game_staging_dir.display())))?;
    unpack_zip_to_dir(&local_zip_path, &game_staging_dir)?;

    if !dir_has_files(&game_staging_dir) {
        return Ok((false, restored_save_source));
    }

    let restore_resp = ludusavi.restore(&name, false)?;
    let (decision, file_count) = summarize_game_entry(&restore_resp, &name);
    crate::desk_log_info!(
        "cloud",
        "Ludusavi restore for app {app_id} ({name}): source={:?}, redirects={redirects_len}, custom_games={custom_games_len}, processed_games={}, processed_bytes={}, decision={decision}, files={file_count}",
        restored_save_source,
        restore_resp.overall.processed_games,
        restore_resp.overall.processed_bytes
    );
    if !ludusavi_restore_succeeded(&restore_resp) {
        crate::desk_log_warn!(
            "cloud",
            "Ludusavi restore processed 0 games for app {app_id} ({name}, decision={decision}, files={file_count}); saves were not written to disk."
        );
        return Ok((false, restored_save_source));
    }

    let synced_sha = save_meta
        .as_ref()
        .map(|m| m.content_sha256.clone())
        .unwrap_or_else(|| hash_directory_contents(&game_staging_dir).unwrap_or_default());
    if restored_save_source != SavePathSource::None {
        record_save_source(sync_state, app_id, restored_save_source);
    }
    record_sync_checkpoint(
        sync_state,
        app_id,
        Some(name),
        synced_sha,
        now,
        CloudSyncDirection::Restore,
    );
    save_state(state_dir, sync_state)?;
    Ok((true, restored_save_source))
}

#[allow(clippy::too_many_arguments)]
fn restore_artifacts_stage(
    steam_root: &Path,
    data_root: &Path,
    staging_root: &Path,
    staging_aether: &Path,
    remote_base: &str,
    rclone: &RcloneAdapter<SystemProcessRunner>,
    app_id: u32,
    account_id: Option<u32>,
    scope: SyncScopeFlags,
    allow_steam_kill: bool,
) -> Result<bool, CloudError> {
    let mut artifacts_synced = false;
    let app_stage = staging_aether.join("apps").join(app_id.to_string());
    if scope.include_lua_manifests || scope.include_achievements {
        let _ = fs::remove_dir_all(&app_stage);
        fs::create_dir_all(&app_stage)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", app_stage.display())))?;
        let aether_zip = staging_root.join(format!("restore_aether_{app_id}.zip"));
        let _ = fs::remove_file(&aether_zip);
        if rclone.copy_file_optional(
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
                restore_lua_and_manifests(steam_root, data_root, app_id, &lua_file, &manifests)?;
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
                                data_root,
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
            if rclone.copy_file_optional(
                &format!("{remote_base}/playtime/UserPlaytime_{target_acc}.json"),
                &pt_file.to_string_lossy(),
            )? && pt_file.is_file()
            {
                restore_playtime_monotone(
                    steam_root,
                    data_root,
                    target_acc,
                    &pt_file,
                    is_steam_running,
                )?;
                artifacts_synced = true;
            }
        }
    }

    Ok(artifacts_synced)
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

    let rclone = build_optional_rclone(settings)?;
    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let staging_root = LocalAppPaths::cloud_staging_dir();
    let staging_saves = staging_root.join("saves");
    let staging_aether = staging_root.join("aether");
    let account_id = resolve_active_account_id(steam_root);

    create_restore_safety_snapshot(&data_root, settings, app_id, account_id, &staging_saves)?;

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
        let (synced, source) = restore_saves_stage(
            app,
            steam_root,
            &data_root,
            &state_dir,
            &staging_root,
            &staging_saves,
            &remote_base,
            rclone.as_ref(),
            &mut sync_state,
            app_id,
            account_id,
            now,
            shared_index,
        )?;
        saves_synced = synced;
        restored_save_source = source;
    }

    if is_sync_cancelled() {
        return Err(CloudError::Cancelled);
    }

    if let Some(ref rc) = rclone {
        artifacts_synced = restore_artifacts_stage(
            steam_root,
            &data_root,
            &staging_root,
            &staging_aether,
            &remote_base,
            rc,
            app_id,
            account_id,
            scope,
            allow_steam_kill,
        )?;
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
}
