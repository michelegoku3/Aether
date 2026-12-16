//! Tauri IPC commands for Cloud Saves.
//!
//! All argument keys are derived by Tauri as `lowerCamelCase` from Rust param
//! names, and the Steam path is always resolved in the backend (§7 & §8).

use crate::achievements::store::default_steam_gate;
use crate::cloud::artifacts::{
    collect_app_artifacts, restore_achievements_monotone, restore_lua_and_manifests,
    restore_playtime_monotone, stage_artifacts_split, stage_collected_artifacts,
    ArtifactSyncOptions,
};
use crate::cloud::engine::{
    build_restore_custom_games, classify_remote_status, decide_smart_sync, detect_save_conflict,
    dir_has_files, evaluate_sync_guards, format_backup_message, format_restore_message,
    hash_directory_contents, plan_conflict_resolution, record_artifact_sync_checkpoint,
    record_pending_conflict, record_save_source, record_sync_checkpoint,
    summarize_directory_contents, LocalSaveSnapshot, SyncRunResult, SyncScopeFlags,
    CLOUD_CONFIG_LOCK, PLAYTIME_GLOBAL_LOCK,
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
    create_safety_snapshot, list_safety_snapshots, restore_safety_snapshot_files, SafetyBackupInfo,
    SafetySnapshotSources,
};
use crate::cloud::save_paths::{
    is_synthetic_custom_game_name, normalize_custom_paths, resolve_save_target_fast,
    resolve_save_target_with_finder, WindowsPathEnv,
};
use crate::cloud::state::{
    current_machine_name, load_or_init_state, save_state, AppCloudState, CloudConflictInfo,
};
use crate::cloud::types::{
    AppSyncPhase, CloudConflictResolution, CloudError, CloudSyncBatchProgress, CloudSyncDirection,
    CloudTransferProgress, LocalMachineContext, RemoteAppStatus, SaveMachineMeta, SavePathSource,
    SmartSyncDecision,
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

fn emit_batch_progress(app: &tauri::AppHandle, progress: CloudSyncBatchProgress) {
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
        return Err(err.to_string());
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

    for path in crate::core::presence_config::aethercore_toml_paths(&app) {
        let _ = crate::core::cloud_config::set_auto_sync_on_exit_in_toml(
            &path,
            updated.cloud_saves_enabled && updated.cloud_auto_sync_on_exit,
        );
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
        return Err(err.to_string());
    }
    crate::desk_log_info!("cloud", "Cloud connection test succeeded for '{provider}'");
    Ok(true)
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
    if settings.cloud_provider.trim().is_empty() {
        return Err("Configure a cloud provider in Settings before syncing.".to_string());
    }

    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let _game_guard = crate::core::game_mutations::acquire(&steam_root, app_id, "cloud_backup")
        .await
        .map_err(|e| format!("Game {app_id} is busy: {e}"))?;
    reset_sync_cancel();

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
    if settings.cloud_provider.trim().is_empty() {
        return Err("Configure a cloud provider in Settings before restoring.".to_string());
    }

    let scope = scope_from_settings(&settings, scope_override);
    if conflict_resolution != Some(CloudConflictResolution::KeepLocal) {
        // Check STEAM_RUNNING guard before acquiring locks so the UI gets an
        // immediate prompt instead of waiting behind an active background sync.
        evaluate_sync_guards(
            app_id,
            CloudSyncDirection::Restore,
            scope,
            allow_steam_kill,
            false,
            is_steam_running(),
        )
        .map_err(|(_, err)| err.to_string())?;
    }

    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let _game_guard = crate::core::game_mutations::acquire(&steam_root, app_id, "cloud_restore")
        .await
        .map_err(|e| format!("Game {app_id} is busy: {e}"))?;
    reset_sync_cancel();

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
    if settings.cloud_provider.trim().is_empty() {
        return Err("Configure a cloud provider in Settings before syncing.".to_string());
    }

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

    if app_ids.is_empty() {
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
    if settings.cloud_provider.trim().is_empty() {
        return Err("Configure a cloud provider before syncing.".to_string());
    }

    let scope = scope_from_settings(&settings, scope_override);
    evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Backup,
        scope,
        false,
        false,
        is_steam_running(),
    )
    .map_err(|(_, err)| err.to_string())?;

    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let _game_guard = crate::core::game_mutations::acquire(&steam_root, app_id, "cloud_smart_sync")
        .await
        .map_err(|e| format!("Game {app_id} is busy: {e}"))?;
    reset_sync_cancel();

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
    );

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let probe_dir = LocalAppPaths::cloud_staging_dir().join(format!(
        "remote_meta_probe_{}_{}",
        std::process::id(),
        now_secs()
    ));
    let _ = fs::remove_dir_all(&probe_dir);
    fs::create_dir_all(&probe_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", probe_dir.display())))?;

    let copy_res = rclone.copy_dir_optional(
        &format!("{remote_base}/saves/.aether_meta"),
        &probe_dir.to_string_lossy(),
    );
    let mut remote_by_app: BTreeMap<u32, SaveMachineMeta> = BTreeMap::new();
    if matches!(copy_res, Ok(true)) {
        if let Ok(entries) = fs::read_dir(&probe_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                {
                    if let Ok(raw) = fs::read_to_string(&path) {
                        if let Ok(meta) = serde_json::from_str::<SaveMachineMeta>(&raw) {
                            if meta.app_id > 0 {
                                remote_by_app.insert(meta.app_id, meta);
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&probe_dir);
    copy_res?;

    let sync_state = load_or_init_state(&state_dir)?;
    let local_entries = build_backup_game_entries(steam_root, &data_root, &sync_state);
    let mut all_app_ids = std::collections::BTreeSet::new();
    for entry in &local_entries {
        all_app_ids.insert(entry.app_id);
    }
    for &app_id in remote_by_app.keys() {
        all_app_ids.insert(app_id);
    }

    let statuses = all_app_ids
        .into_iter()
        .map(|app_id| {
            classify_remote_status(
                app_id,
                sync_state.apps.get(&app_id),
                remote_by_app.get(&app_id),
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
    let scope = scope_from_settings(settings, scope_override);
    if !scope.include_saves {
        return run_backup_game_blocking(
            app,
            steam_root,
            settings,
            app_id,
            BackupRunOptions {
                scope_override,
                ..Default::default()
            },
        );
    }

    let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
    let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
    let rclone = RcloneAdapter::new(
        rclone_exe,
        LocalAppPaths::cloud_rclone_config_path(),
        SystemProcessRunner,
    );

    let state_dir = LocalAppPaths::state_dir();
    let staging_saves = LocalAppPaths::cloud_staging_dir().join("saves");
    fs::create_dir_all(&staging_saves)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_saves.display())))?;

    let mut sync_state = load_or_init_state(&state_dir)?;
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let now = now_secs();
    let account_id = resolve_active_account_id(steam_root);

    let remote_meta_spec = format!("{remote_base}/saves/.aether_meta/{app_id}.json");
    let temp_meta = LocalAppPaths::cloud_staging_dir().join(format!("smart_meta_{app_id}.json"));
    let remote_meta: Option<SaveMachineMeta> =
        if rclone.copy_file_optional(&remote_meta_spec, &temp_meta.to_string_lossy())? {
            let parsed = fs::read_to_string(&temp_meta)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok());
            let _ = fs::remove_file(&temp_meta);
            parsed
        } else {
            None
        };

    // Stage local saves into the staging directory (read-only on game files) to
    // compute the local content digest and file/size summary.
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
        LudusaviAdapter::new(ludusavi_exe, ludusavi_cfg_dir.clone(), SystemProcessRunner);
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
    let decision = decide_smart_sync(
        remote_meta.as_ref().map(|m| m.content_sha256.as_str()),
        local_summary.as_ref().map(|(sha, _, _)| sha.as_str()),
        last_synced_sha,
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
                message: "Cloud saves are already up to date.".to_string(),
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
        SmartSyncDecision::Backup => run_backup_game_blocking(
            app,
            steam_root,
            settings,
            app_id,
            BackupRunOptions {
                scope_override,
                skip_manifest_update: true,
                ..Default::default()
            },
        ),
        SmartSyncDecision::Restore => run_restore_game_blocking(
            app,
            steam_root,
            settings,
            app_id,
            allow_steam_kill,
            None,
            scope_override,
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

    let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
    let rclone = RcloneAdapter::new(
        rclone_exe,
        LocalAppPaths::cloud_rclone_config_path(),
        SystemProcessRunner,
    );

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let staging_root = LocalAppPaths::cloud_staging_dir();
    let staging_saves = staging_root.join("saves");
    let batch_manifests = staging_root.join("batch_manifests");
    let batch_mutable = staging_root.join("batch_mutable");

    fs::create_dir_all(&staging_saves)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", staging_saves.display())))?;
    let _ = fs::remove_dir_all(&batch_manifests);
    let _ = fs::remove_dir_all(&batch_mutable);
    fs::create_dir_all(&batch_manifests)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", batch_manifests.display())))?;
    fs::create_dir_all(&batch_mutable)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", batch_mutable.display())))?;

    let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
    let base_ludusavi_cfg = LudusaviConfig {
        backup_path: staging_saves.clone(),
        format: LudusaviBackupFormat::Zip,
        redirects: Vec::new(),
        steam_root: Some(steam_root.to_path_buf()),
        custom_games: Vec::new(),
    };
    let mut ludusavi = if settings.cloud_include_saves {
        let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
        write_config_yaml(&ludusavi_cfg_dir, &base_ludusavi_cfg)?;
        Some(LudusaviAdapter::new(
            ludusavi_exe,
            ludusavi_cfg_dir.clone(),
            SystemProcessRunner,
        ))
    } else {
        None
    };

    let mut sync_state = load_or_init_state(&state_dir)?;
    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let account_id = resolve_active_account_id(steam_root);
    let ufs_configs = if settings.cloud_include_saves {
        read_apps_ufs_configs(steam_root, app_ids)
    } else {
        std::collections::HashMap::new()
    };
    let install_proj = if settings.cloud_include_saves {
        SteamLibraryScanner::new(steam_root).install_projection()
    } else {
        BTreeMap::new()
    };
    let total = app_ids.len();

    let mut results = Vec::with_capacity(total);
    let mut pending_artifact_apps: Vec<(u32, Option<String>, SavePathSource)> = Vec::new();
    let mut synced_count = 0usize;
    let mut conflict_count = 0usize;
    let mut failed_count = 0usize;
    let mut completed = 0usize;

    emit_batch_progress(
        app,
        CloudSyncBatchProgress {
            active: true,
            completed: 0,
            total,
            current_app_id: None,
            current_stage: "Scanning games...".to_string(),
            synced: 0,
            conflicts: 0,
            failed: 0,
            cancelled: false,
        },
    );

    crate::desk_log_info!("cloud", "Starting cloud sync-all for {total} game(s)");

    // Phase 1: check/upload per-game saves and stage Aether artifacts locally.
    for (idx, &app_id) in app_ids.iter().enumerate() {
        if is_sync_cancelled() {
            crate::desk_log_info!(
                "cloud",
                "Cloud sync-all cancelled after {completed}/{total} game(s)"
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
                current_stage: "Checking saves...".to_string(),
                synced: synced_count,
                conflicts: conflict_count,
                failed: failed_count,
                cancelled: false,
            },
        );

        let now = now_secs();
        let scope = SyncScopeFlags {
            include_saves: settings.cloud_include_saves,
            include_achievements: settings.cloud_include_achievements,
            include_playtime: settings.cloud_include_playtime && idx == 0,
            include_lua_manifests: settings.cloud_include_lua_manifests,
        };
        if let Err((_, err)) = evaluate_sync_guards(
            app_id,
            CloudSyncDirection::Backup,
            scope,
            false,
            false,
            is_steam_running(),
        ) {
            failed_count += 1;
            completed = idx + 1;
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
            continue;
        }

        let mut saves_synced = false;
        let mut resolved_game_name: Option<String> = None;
        let mut resolved_save_source = SavePathSource::None;
        let mut game_aborted = false;

        if let Some(lud) = ludusavi.as_mut() {
            lud.set_skip_manifest_update(idx > 0);
            let custom_paths = sync_state
                .apps
                .get(&app_id)
                .map(|s| s.custom_save_paths.clone())
                .unwrap_or_default();
            let path_env = WindowsPathEnv::from_system(
                steam_root,
                account_id.map(|id| id.to_string()),
                resolve_game_install_dir(&install_proj, app_id),
            );
            match resolve_save_target_with_finder(
                app_id,
                &custom_paths,
                ufs_configs.get(&app_id),
                &path_env,
                |id| lud.find_by_steam_id(id),
            ) {
                Ok(target) => {
                    resolved_save_source = target.source;
                    record_save_source(&mut sync_state, app_id, target.source);
                    if let Some(game_name) = target.game_name.clone() {
                        resolved_game_name = Some(game_name.clone());
                        if let Some(custom_game) = target.to_custom_game() {
                            let mut cfg_with_custom = base_ludusavi_cfg.clone();
                            cfg_with_custom.custom_games = vec![custom_game];
                            if let Err(err) = write_config_yaml(&ludusavi_cfg_dir, &cfg_with_custom)
                            {
                                failed_count += 1;
                                game_aborted = true;
                                results.push(SyncRunResult {
                                    app_id,
                                    phase: AppSyncPhase::Failed,
                                    direction: CloudSyncDirection::Backup,
                                    conflict: None,
                                    synced_at: None,
                                    message: err.to_string(),
                                    saves_synced: false,
                                    artifacts_synced: false,
                                    save_source: resolved_save_source,
                                });
                            }
                        }
                        if !game_aborted {
                            lud.set_skip_manifest_update(true);
                            match lud.backup(&game_name, false) {
                                Err(err) => {
                                    failed_count += 1;
                                    game_aborted = true;
                                    let clean = sanitize_rclone_output(&err.to_string());
                                    crate::desk_log_warn!(
                                        "cloud",
                                        "Ludusavi backup failed for app {app_id} ({game_name}): {clean}"
                                    );
                                    results.push(SyncRunResult {
                                        app_id,
                                        phase: AppSyncPhase::Failed,
                                        direction: CloudSyncDirection::Backup,
                                        conflict: None,
                                        synced_at: None,
                                        message: err.to_string(),
                                        saves_synced: false,
                                        artifacts_synced: false,
                                        save_source: resolved_save_source,
                                    });
                                }
                                Ok(backup_resp) => {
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
                                        let save_step =
                                            (|| -> Result<Option<SyncRunResult>, CloudError> {
                                                if is_sync_cancelled() {
                                                    return Err(CloudError::Cancelled);
                                                }
                                                let (
                                                    local_sha,
                                                    local_file_count,
                                                    local_total_bytes,
                                                ) = summarize_directory_contents(
                                                    &game_staging_dir,
                                                )?;
                                                let machine_name = current_machine_name();
                                                let remote_meta_spec = format!(
                                                "{remote_base}/saves/.aether_meta/{app_id}.json"
                                            );
                                                let temp_meta = staging_root
                                                    .join(format!("meta_{app_id}.json"));
                                                let remote_meta: Option<SaveMachineMeta> = if rclone
                                                    .copy_file_optional(
                                                        &remote_meta_spec,
                                                        &temp_meta.to_string_lossy(),
                                                    )? {
                                                    let parsed = fs::read_to_string(&temp_meta)
                                                        .ok()
                                                        .and_then(|s| {
                                                            serde_json::from_str(&s).ok()
                                                        });
                                                    let _ = fs::remove_file(&temp_meta);
                                                    parsed
                                                } else {
                                                    None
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
                                                    record_pending_conflict(
                                                        &mut sync_state,
                                                        conflict.clone(),
                                                    );
                                                    save_state(&state_dir, &sync_state)?;
                                                    return Ok(Some(SyncRunResult {
                                                        app_id,
                                                        phase: AppSyncPhase::Conflict,
                                                        direction: CloudSyncDirection::Backup,
                                                        conflict: Some(conflict),
                                                        synced_at: None,
                                                        message:
                                                            "Remote saves diverged since last sync."
                                                                .to_string(),
                                                        saves_synced: false,
                                                        artifacts_synced: false,
                                                        save_source: resolved_save_source,
                                                    }));
                                                }

                                                emit_batch_progress(
                                                    app,
                                                    CloudSyncBatchProgress {
                                                        active: true,
                                                        completed: idx,
                                                        total,
                                                        current_app_id: Some(app_id),
                                                        current_stage: "Uploading saves..."
                                                            .to_string(),
                                                        synced: synced_count,
                                                        conflicts: conflict_count,
                                                        failed: failed_count,
                                                        cancelled: false,
                                                    },
                                                );

                                                let mut progress_cb = |p: CloudTransferProgress| {
                                                    emit_progress(app, p);
                                                };
                                                rclone.sync_dir(
                                                    &game_staging_dir.to_string_lossy(),
                                                    &format!("{remote_base}/saves/{game_name}"),
                                                    Some(app_id),
                                                    Some(&mut progress_cb),
                                                )?;

                                                let meta = SaveMachineMeta {
                                                    app_id,
                                                    ludusavi_game_name: Some(game_name.clone()),
                                                    source_user_profile: std::env::var(
                                                        "USERPROFILE",
                                                    )
                                                    .unwrap_or_default(),
                                                    source_steam_root: steam_root
                                                        .to_string_lossy()
                                                        .into_owned(),
                                                    source_account_id: account_id
                                                        .map(|id| id.to_string()),
                                                    updated_at: now,
                                                    content_sha256: local_sha.clone(),
                                                    machine_id: sync_state.machine_id.clone(),
                                                    save_source: resolved_save_source,
                                                    custom_save_paths: target.custom_files.clone(),
                                                    machine_name: Some(machine_name),
                                                    file_count: Some(local_file_count),
                                                    total_bytes: Some(local_total_bytes),
                                                };
                                                let meta_bytes = serde_json::to_vec_pretty(&meta)
                                                    .map_err(|e| {
                                                    CloudError::InvalidData(format!(
                                                        "serialize meta: {e}"
                                                    ))
                                                })?;
                                                write_atomic(&temp_meta, &meta_bytes).map_err(
                                                    |e| CloudError::Io(format!("write meta: {e}")),
                                                )?;
                                                rclone.copy_file(
                                                    &temp_meta.to_string_lossy(),
                                                    &remote_meta_spec,
                                                )?;
                                                let _ = fs::remove_file(&temp_meta);

                                                record_sync_checkpoint(
                                                    &mut sync_state,
                                                    app_id,
                                                    Some(game_name.clone()),
                                                    local_sha,
                                                    now,
                                                    CloudSyncDirection::Backup,
                                                );
                                                save_state(&state_dir, &sync_state)?;
                                                Ok(None)
                                            })();

                                        match save_step {
                                            Ok(Some(conflict_res)) => {
                                                conflict_count += 1;
                                                game_aborted = true;
                                                results.push(conflict_res);
                                            }
                                            Ok(None) => {
                                                saves_synced = true;
                                            }
                                            Err(CloudError::Cancelled) => {
                                                break;
                                            }
                                            Err(err) => {
                                                failed_count += 1;
                                                game_aborted = true;
                                                let clean =
                                                    sanitize_rclone_output(&err.to_string());
                                                crate::desk_log_warn!(
                                                    "cloud",
                                                    "Save upload failed for app {app_id}: {clean}"
                                                );
                                                results.push(SyncRunResult {
                                                    app_id,
                                                    phase: AppSyncPhase::Failed,
                                                    direction: CloudSyncDirection::Backup,
                                                    conflict: None,
                                                    synced_at: None,
                                                    message: err.to_string(),
                                                    saves_synced: false,
                                                    artifacts_synced: false,
                                                    save_source: resolved_save_source,
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    failed_count += 1;
                    game_aborted = true;
                    let clean = sanitize_rclone_output(&err.to_string());
                    crate::desk_log_warn!(
                        "cloud",
                        "Ludusavi lookup failed for app {app_id}: {clean}"
                    );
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
        }

        if is_sync_cancelled() {
            break;
        }

        if !game_aborted {
            let collected = collect_app_artifacts(
                &data_root,
                app_id,
                account_id,
                ArtifactSyncOptions {
                    include_achievements: scope.include_achievements,
                    include_playtime: scope.include_playtime,
                    include_lua_manifests: scope.include_lua_manifests,
                },
            );
            match stage_artifacts_split(&collected, &batch_manifests, &batch_mutable, app_id) {
                Ok(staged) => {
                    if saves_synced {
                        synced_count += 1;
                        results.push(SyncRunResult {
                            app_id,
                            phase: AppSyncPhase::Synced,
                            direction: CloudSyncDirection::Backup,
                            conflict: None,
                            synced_at: Some(now),
                            message: format_backup_message(true, staged > 0, resolved_save_source),
                            saves_synced: true,
                            artifacts_synced: staged > 0,
                            save_source: resolved_save_source,
                        });
                    } else if staged > 0 {
                        pending_artifact_apps.push((
                            app_id,
                            resolved_game_name,
                            resolved_save_source,
                        ));
                    } else {
                        synced_count += 1;
                        results.push(SyncRunResult {
                            app_id,
                            phase: AppSyncPhase::Synced,
                            direction: CloudSyncDirection::Backup,
                            conflict: None,
                            synced_at: Some(now),
                            message: format_backup_message(false, false, resolved_save_source),
                            saves_synced: false,
                            artifacts_synced: false,
                            save_source: resolved_save_source,
                        });
                    }
                }
                Err(err) => {
                    failed_count += 1;
                    results.push(SyncRunResult {
                        app_id,
                        phase: AppSyncPhase::Failed,
                        direction: CloudSyncDirection::Backup,
                        conflict: None,
                        synced_at: None,
                        message: err.to_string(),
                        saves_synced: false,
                        artifacts_synced: false,
                        save_source: resolved_save_source,
                    });
                }
            }
        }

        completed = idx + 1;
        crate::desk_log_info!(
            "cloud",
            "Sync-all scanned {completed}/{total} (app {app_id}, saves_synced={saves_synced})"
        );
    }

    // Phase 2: upload all staged Aether artifacts in at most two batched rclone calls.
    if !is_sync_cancelled() {
        let manifests_apps_dir = batch_manifests.join("apps");
        let mut batch_upload_err: Option<CloudError> = None;

        if dir_has_files(&manifests_apps_dir) {
            emit_batch_progress(
                app,
                CloudSyncBatchProgress {
                    active: true,
                    completed,
                    total,
                    current_app_id: None,
                    current_stage: "Uploading manifests...".to_string(),
                    synced: synced_count,
                    conflicts: conflict_count,
                    failed: failed_count,
                    cancelled: false,
                },
            );
            crate::desk_log_info!("cloud", "Uploading batched manifests to cloud");
            let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
            if let Err(err) = rclone.copy_ignore_existing(
                &manifests_apps_dir.to_string_lossy(),
                &format!("{remote_base}/aether/apps"),
                None,
                Some(&mut progress_cb),
            ) {
                batch_upload_err = Some(err);
            }
        }

        if batch_upload_err.is_none() && !is_sync_cancelled() && dir_has_files(&batch_mutable) {
            emit_batch_progress(
                app,
                CloudSyncBatchProgress {
                    active: true,
                    completed,
                    total,
                    current_app_id: None,
                    current_stage: "Uploading Aether data...".to_string(),
                    synced: synced_count,
                    conflicts: conflict_count,
                    failed: failed_count,
                    cancelled: false,
                },
            );
            crate::desk_log_info!("cloud", "Uploading batched Aether data to cloud");
            let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
            if let Err(err) = rclone.copy_dir(
                &batch_mutable.to_string_lossy(),
                &format!("{remote_base}/aether"),
                None,
                Some(&mut progress_cb),
            ) {
                batch_upload_err = Some(err);
            }
        }

        match batch_upload_err {
            None if !is_sync_cancelled() => {
                let batch_now = now_secs();
                let had_pending = !pending_artifact_apps.is_empty();
                for (app_id, game_name, save_source) in pending_artifact_apps {
                    record_artifact_sync_checkpoint(
                        &mut sync_state,
                        app_id,
                        game_name,
                        batch_now,
                        CloudSyncDirection::Backup,
                    );
                    synced_count += 1;
                    results.push(SyncRunResult {
                        app_id,
                        phase: AppSyncPhase::Synced,
                        direction: CloudSyncDirection::Backup,
                        conflict: None,
                        synced_at: Some(batch_now),
                        message: format_backup_message(false, true, save_source),
                        saves_synced: false,
                        artifacts_synced: true,
                        save_source,
                    });
                }
                if had_pending {
                    save_state(&state_dir, &sync_state)?;
                }
            }
            Some(CloudError::Cancelled) | None => {}
            Some(err) => {
                let clean = sanitize_rclone_output(&err.to_string());
                crate::desk_log_warn!("cloud", "Batched Aether artifact upload failed: {clean}");
                for (app_id, _, save_source) in pending_artifact_apps {
                    failed_count += 1;
                    results.push(SyncRunResult {
                        app_id,
                        phase: AppSyncPhase::Failed,
                        direction: CloudSyncDirection::Backup,
                        conflict: None,
                        synced_at: None,
                        message: err.to_string(),
                        saves_synced: false,
                        artifacts_synced: false,
                        save_source,
                    });
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&batch_manifests);
    let _ = fs::remove_dir_all(&batch_mutable);

    let cancelled = is_sync_cancelled();
    emit_batch_progress(
        app,
        CloudSyncBatchProgress {
            active: false,
            completed: if cancelled { completed } else { total },
            total,
            current_app_id: None,
            current_stage: if cancelled {
                "Cancelled".to_string()
            } else {
                "Completed".to_string()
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

    let picker = app
        .dialog()
        .file()
        .set_title("Select game save folder")
        .set_directory(&start_dir);

    match picker.blocking_pick_folder() {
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
        &LocalAppPaths::cloud_safety_dir(),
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
    let _game_guard = crate::core::game_mutations::acquire(&steam_root, app_id, "cloud_safety")
        .await
        .map_err(|e| format!("Game {app_id} is busy: {e}"))?;

    tauri::async_runtime::spawn_blocking(move || {
        let _proc_lock = CloudProcessLock::acquire_with_timeout(
            &LocalAppPaths::state_dir(),
            PROCESS_LOCK_TIMEOUT,
        )?;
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
            &LocalAppPaths::cloud_safety_dir(),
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
    .map_err(String::from)
}

fn run_backup_game_blocking(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    opts: BackupRunOptions,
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
        false,
        is_steam_running(),
    )
    .map_err(|(_, err)| err)?;

    let _proc_lock =
        CloudProcessLock::acquire_with_timeout(&LocalAppPaths::state_dir(), PROCESS_LOCK_TIMEOUT)?;

    let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
    let rclone = RcloneAdapter::new(
        rclone_exe,
        LocalAppPaths::cloud_rclone_config_path(),
        SystemProcessRunner,
    );

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let staging_saves = LocalAppPaths::cloud_staging_dir().join("saves");
    let staging_aether = LocalAppPaths::cloud_staging_dir().join("aether");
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

                let remote_meta_spec = format!("{remote_base}/saves/.aether_meta/{app_id}.json");
                let temp_meta =
                    LocalAppPaths::cloud_staging_dir().join(format!("meta_{app_id}.json"));
                let remote_meta: Option<SaveMachineMeta> = if !opts.force_keep_local
                    && rclone.copy_file_optional(&remote_meta_spec, &temp_meta.to_string_lossy())?
                {
                    let parsed = fs::read_to_string(&temp_meta)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok());
                    let _ = fs::remove_file(&temp_meta);
                    parsed
                } else {
                    None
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

                let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
                rclone.sync_dir(
                    &game_staging_dir.to_string_lossy(),
                    &format!("{remote_base}/saves/{game_name}"),
                    Some(app_id),
                    Some(&mut progress_cb),
                )?;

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
                    machine_name: Some(machine_name),
                    file_count: Some(local_file_count),
                    total_bytes: Some(local_total_bytes),
                };
                let meta_bytes = serde_json::to_vec_pretty(&meta)
                    .map_err(|e| CloudError::InvalidData(format!("serialize meta: {e}")))?;
                write_atomic(&temp_meta, &meta_bytes)
                    .map_err(|e| CloudError::Io(format!("write meta: {e}")))?;
                rclone.copy_file(&temp_meta.to_string_lossy(), &remote_meta_spec)?;
                let _ = fs::remove_file(&temp_meta);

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
                    "No local saves found for app {app_id} ({game_name}, source={:?}); skipping saves upload.",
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

    let collected = collect_app_artifacts(
        &data_root,
        app_id,
        account_id,
        ArtifactSyncOptions {
            include_achievements: scope.include_achievements,
            include_playtime: scope.include_playtime,
            include_lua_manifests: scope.include_lua_manifests,
        },
    );
    let staged = stage_collected_artifacts(&collected, &staging_aether, app_id)?;
    if staged > 0 {
        let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
        let manifests_dir = staging_aether
            .join("apps")
            .join(app_id.to_string())
            .join("manifests");
        if dir_has_files(&manifests_dir) {
            rclone.copy_ignore_existing(
                &manifests_dir.to_string_lossy(),
                &format!("{remote_base}/aether/apps/{app_id}/manifests"),
                Some(app_id),
                Some(&mut progress_cb),
            )?;
        }
        for sub in ["lua", "achievements"] {
            let dir = staging_aether
                .join("apps")
                .join(app_id.to_string())
                .join(sub);
            if dir_has_files(&dir) {
                rclone.sync_dir(
                    &dir.to_string_lossy(),
                    &format!("{remote_base}/aether/apps/{app_id}/{sub}"),
                    Some(app_id),
                    Some(&mut progress_cb),
                )?;
            }
        }
        let pt_dir = staging_aether.join("playtime");
        if scope.include_playtime && dir_has_files(&pt_dir) {
            rclone.sync_dir(
                &pt_dir.to_string_lossy(),
                &format!("{remote_base}/aether/playtime"),
                Some(app_id),
                Some(&mut progress_cb),
            )?;
        }
        artifacts_synced = true;
        if !saves_synced {
            record_artifact_sync_checkpoint(
                &mut sync_state,
                app_id,
                resolved_game_name,
                now,
                CloudSyncDirection::Backup,
            );
            save_state(&state_dir, &sync_state)?;
        }
    }

    Ok(SyncRunResult {
        app_id,
        phase: AppSyncPhase::Synced,
        direction: CloudSyncDirection::Backup,
        conflict: None,
        synced_at: Some(now),
        message: format_backup_message(saves_synced, artifacts_synced, resolved_save_source),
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
    let scope = scope_from_settings(settings, scope_override);
    evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Restore,
        scope,
        allow_steam_kill,
        false,
        is_steam_running(),
    )
    .map_err(|(_, err)| err)?;

    let _proc_lock =
        CloudProcessLock::acquire_with_timeout(&LocalAppPaths::state_dir(), PROCESS_LOCK_TIMEOUT)?;

    if (scope.include_achievements || scope.include_playtime) && allow_steam_kill {
        default_steam_gate(steam_root, true).map_err(|msg| CloudError::ProcessFailed {
            tool: "steam".to_string(),
            detail: msg,
        })?;
    }

    let rclone_exe = require_tool_ready(ExternalToolId::Rclone)?;
    let rclone = RcloneAdapter::new(
        rclone_exe,
        LocalAppPaths::cloud_rclone_config_path(),
        SystemProcessRunner,
    );

    let data_root = LocalAppPaths::data_root();
    let state_dir = LocalAppPaths::state_dir();
    let staging_saves = LocalAppPaths::cloud_staging_dir().join("saves");
    let staging_aether = LocalAppPaths::cloud_staging_dir().join("aether");
    let account_id = resolve_active_account_id(steam_root);

    // Pre-restore safety snapshot (§2.2).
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
    let _ = create_safety_snapshot(&LocalAppPaths::cloud_safety_dir(), app_id, &safety_sources);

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
        let remote_meta_spec = format!("{remote_base}/saves/.aether_meta/{app_id}.json");
        let temp_meta = LocalAppPaths::cloud_staging_dir().join(format!("meta_{app_id}.json"));
        let remote_meta: Option<SaveMachineMeta> =
            if rclone.copy_file_optional(&remote_meta_spec, &temp_meta.to_string_lossy())? {
                let parsed = fs::read_to_string(&temp_meta)
                    .ok()
                    .and_then(|s| serde_json::from_str(&s).ok());
                let _ = fs::remove_file(&temp_meta);
                parsed
            } else {
                None
            };

        let redirects = remote_meta.as_ref().map_or_else(Vec::new, |meta| {
            build_redirects(
                meta,
                &LocalMachineContext {
                    user_profile: std::env::var("USERPROFILE").unwrap_or_default(),
                    steam_root: steam_root.to_string_lossy().into_owned(),
                    account_id: account_id.map(|id| id.to_string()),
                },
            )
        });
        let custom_games = build_restore_custom_games(remote_meta.as_ref());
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
        let game_name = remote_meta
            .as_ref()
            .and_then(|m| m.ludusavi_game_name.clone())
            .or_else(|| ludusavi.find_by_steam_id(app_id).ok().flatten());

        if let Some(meta) = &remote_meta {
            restored_save_source = meta.save_source;
        }

        if let Some(name) = game_name {
            let game_staging_dir = staging_saves.join(&name);
            let _ = fs::remove_dir_all(&game_staging_dir);
            fs::create_dir_all(&game_staging_dir).map_err(|e| {
                CloudError::Io(format!("create {}: {e}", game_staging_dir.display()))
            })?;

            let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
            let sync_res = rclone.sync_dir(
                &format!("{remote_base}/saves/{name}"),
                &game_staging_dir.to_string_lossy(),
                Some(app_id),
                Some(&mut progress_cb),
            );
            match sync_res {
                Ok(()) => {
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
                            let synced_sha = remote_meta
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
                    } else {
                        crate::desk_log_info!(
                            "cloud",
                            "No cloud save files found for app {app_id} ({name}); continuing with Aether artifacts."
                        );
                    }
                }
                Err(CloudError::Cancelled) => return Err(CloudError::Cancelled),
                Err(CloudError::AuthExpired(detail)) => {
                    return Err(CloudError::AuthExpired(detail))
                }
                Err(err) if remote_meta.is_some() => return Err(err),
                Err(_) => {
                    crate::desk_log_info!(
                        "cloud",
                        "No cloud saves folder found for app {app_id} ({name}); continuing with Aether artifacts."
                    );
                }
            }
        } else {
            crate::desk_log_info!(
                "cloud",
                "No cloud save metadata or Ludusavi match for app {app_id}; restoring Aether artifacts only."
            );
        }
    }

    if is_sync_cancelled() {
        return Err(CloudError::Cancelled);
    }

    let app_stage = staging_aether.join("apps").join(app_id.to_string());
    if scope.include_lua_manifests || scope.include_achievements {
        let _ = fs::remove_dir_all(&app_stage);
        fs::create_dir_all(&app_stage)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", app_stage.display())))?;
        let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
        match rclone.copy_dir(
            &format!("{remote_base}/aether/apps/{app_id}"),
            &app_stage.to_string_lossy(),
            Some(app_id),
            Some(&mut progress_cb),
        ) {
            Ok(()) => {}
            Err(CloudError::Cancelled) => return Err(CloudError::Cancelled),
            Err(CloudError::AuthExpired(detail)) => return Err(CloudError::AuthExpired(detail)),
            Err(err) => {
                crate::desk_log_debug!(
                    "cloud",
                    "No remote Aether app folder for app {app_id}: {}",
                    sanitize_rclone_output(&err.to_string())
                );
            }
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
                restore_lua_and_manifests(steam_root, &data_root, app_id, &lua_file, &manifests)?;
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
            let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
            match rclone.copy_dir(
                &format!("{remote_base}/aether/playtime"),
                &pt_stage.to_string_lossy(),
                Some(app_id),
                Some(&mut progress_cb),
            ) {
                Ok(()) => {}
                Err(CloudError::Cancelled) => return Err(CloudError::Cancelled),
                Err(CloudError::AuthExpired(detail)) => {
                    return Err(CloudError::AuthExpired(detail))
                }
                Err(err) => {
                    crate::desk_log_debug!(
                        "cloud",
                        "No remote Aether playtime folder for app {app_id}: {}",
                        sanitize_rclone_output(&err.to_string())
                    );
                }
            }
            if let Ok(entries) = fs::read_dir(&pt_stage) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                    {
                        restore_playtime_monotone(
                            steam_root,
                            &data_root,
                            target_acc,
                            &path,
                            is_steam_running,
                        )?;
                        artifacts_synced = true;
                        break;
                    }
                }
            }
        }
    }

    if artifacts_synced && !saves_synced {
        record_artifact_sync_checkpoint(
            &mut sync_state,
            app_id,
            None,
            now,
            CloudSyncDirection::Restore,
        );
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
