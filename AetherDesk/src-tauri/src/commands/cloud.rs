//! Tauri IPC commands for Cloud Saves.
//!
//! All argument keys are derived by Tauri as `lowerCamelCase` from Rust param
//! names, and the Steam path is always resolved in the backend (§7 & §8).

use crate::achievements::store::default_steam_gate;
use crate::cloud::artifacts::{
    collect_app_artifacts, restore_achievements_monotone, restore_lua_and_manifests,
    restore_playtime_monotone, stage_collected_artifacts, ArtifactSyncOptions,
};
use crate::cloud::engine::{
    detect_save_conflict, dir_has_files, evaluate_sync_guards, hash_directory_contents,
    plan_conflict_resolution, record_artifact_sync_checkpoint, record_pending_conflict,
    record_sync_checkpoint, SyncRunResult, SyncScopeFlags, CLOUD_CONFIG_LOCK, PLAYTIME_GLOBAL_LOCK,
};
use crate::cloud::lock::CloudProcessLock;
use crate::cloud::ludusavi::{
    write_config_yaml, LudusaviAdapter, LudusaviBackupFormat, LudusaviConfig,
};
use crate::cloud::rclone::{
    cancel_active_oauth, remote_spec, sanitize_rclone_output, CloudProviderConfig, RcloneAdapter,
};
use crate::cloud::redirects::build_redirects;
use crate::cloud::runner::SystemProcessRunner;
use crate::cloud::safety::{
    create_safety_snapshot, list_safety_snapshots, restore_safety_snapshot_files, SafetyBackupInfo,
    SafetySnapshotSources,
};
use crate::cloud::state::{load_or_init_state, save_state, AppCloudState};
use crate::cloud::types::{
    AppSyncPhase, CloudConflictResolution, CloudError, CloudSyncDirection, CloudTransferProgress,
    LocalMachineContext, SaveMachineMeta,
};
use crate::commands::command_steam_path;
use crate::core::paths::LocalAppPaths;
use crate::core::settings::SettingsManager;
use crate::core::state_io::write_atomic;
use crate::core::steam_process::is_steam_running_fresh as is_steam_running;
use crate::external_tools::catalog::{
    inspect_status, ExternalToolId, ExternalToolState, ExternalToolStatus,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::Emitter;

pub const CLOUD_TRANSFER_PROGRESS_EVENT: &str = "cloud-transfer-progress";
const PROCESS_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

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
) -> Result<SyncRunResult, String> {
    cloud_backup_game_with_options(app, app_id, BackupRunOptions::default()).await
}

#[tauri::command]
pub async fn cloud_restore_game(
    app: tauri::AppHandle,
    app_id: u32,
    allow_steam_kill: bool,
    conflict_resolution: Option<CloudConflictResolution>,
) -> Result<SyncRunResult, String> {
    if app_id == 0 {
        return Err("Valid Steam AppID is required.".to_string());
    }
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let settings = SettingsManager::new(&app).load();
    if settings.cloud_provider.trim().is_empty() {
        return Err("Configure a cloud provider in Settings before restoring.".to_string());
    }

    let _cfg_guard = CLOUD_CONFIG_LOCK.lock().await;
    let _pt_guard = PLAYTIME_GLOBAL_LOCK.lock().await;
    let _game_guard = crate::core::game_mutations::acquire(&steam_root, app_id, "cloud_restore")
        .await
        .map_err(|e| format!("Game {app_id} is busy: {e}"))?;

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

    let mut results = Vec::with_capacity(app_ids.len());
    for (idx, app_id) in app_ids.into_iter().enumerate() {
        // Refresh Ludusavi's manifest and upload the shared playtime file at
        // most once per batch run instead of repeating on every game.
        let opts = BackupRunOptions {
            force_keep_local: false,
            skip_manifest_update: idx > 0,
            include_playtime_override: if idx > 0 { Some(false) } else { None },
        };
        match cloud_backup_game_with_options(app.clone(), app_id, opts).await {
            Ok(res) => results.push(res),
            Err(err) => results.push(SyncRunResult {
                app_id,
                phase: AppSyncPhase::Failed,
                direction: CloudSyncDirection::Backup,
                conflict: None,
                synced_at: None,
                message: err,
            }),
        }
    }
    Ok(results)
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
        restore_safety_snapshot_files(
            &LocalAppPaths::cloud_safety_dir(),
            &LocalAppPaths::data_root(),
            app_id,
            &snapshot_id,
        )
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
    let _proc_lock =
        CloudProcessLock::acquire_with_timeout(&LocalAppPaths::state_dir(), PROCESS_LOCK_TIMEOUT)?;

    let scope = SyncScopeFlags {
        include_saves: settings.cloud_include_saves,
        include_achievements: settings.cloud_include_achievements,
        include_playtime: opts
            .include_playtime_override
            .unwrap_or(settings.cloud_include_playtime),
        include_lua_manifests: settings.cloud_include_lua_manifests,
    };
    evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Backup,
        scope,
        false,
        false,
        is_steam_running(),
    )
    .map_err(|(_, err)| err)?;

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
    let mut resolved_game_name: Option<String> = None;

    if scope.include_saves {
        let ludusavi_exe = require_tool_ready(ExternalToolId::Ludusavi)?;
        let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
        let cfg = LudusaviConfig {
            backup_path: staging_saves.clone(),
            format: LudusaviBackupFormat::Zip,
            redirects: Vec::new(),
            steam_root: Some(steam_root.to_path_buf()),
        };
        write_config_yaml(&ludusavi_cfg_dir, &cfg)?;

        let mut ludusavi =
            LudusaviAdapter::new(ludusavi_exe, ludusavi_cfg_dir, SystemProcessRunner)
                .with_skip_manifest_update(opts.skip_manifest_update);
        if let Some(game_name) = ludusavi.find_by_steam_id(app_id)? {
            resolved_game_name = Some(game_name.clone());
            // `find_by_steam_id` already checked the manifest if needed.
            ludusavi.set_skip_manifest_update(true);
            ludusavi.backup(&game_name, false)?;
            let game_staging_dir = staging_saves.join(&game_name);
            if dir_has_files(&game_staging_dir) {
                let local_sha = hash_directory_contents(&game_staging_dir)?;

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

                if let Some(conflict) = detect_save_conflict(
                    app_id,
                    sync_state.apps.get(&app_id),
                    &local_sha,
                    now,
                    &sync_state.machine_id,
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
                    "No local saves found by Ludusavi for app {app_id} ({game_name}); skipping saves upload."
                );
            }
        } else {
            crate::desk_log_info!(
                "cloud",
                "App {app_id} is not indexed by Ludusavi; syncing Aether artifacts only."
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
        message: "Cloud backup completed.".to_string(),
    })
}

fn run_restore_game_blocking(
    app: &tauri::AppHandle,
    steam_root: &Path,
    settings: &crate::core::settings::AppSettings,
    app_id: u32,
    allow_steam_kill: bool,
    conflict_resolution: Option<CloudConflictResolution>,
) -> Result<SyncRunResult, CloudError> {
    let _proc_lock =
        CloudProcessLock::acquire_with_timeout(&LocalAppPaths::state_dir(), PROCESS_LOCK_TIMEOUT)?;

    let scope = SyncScopeFlags {
        include_saves: settings.cloud_include_saves,
        include_achievements: settings.cloud_include_achievements,
        include_playtime: settings.cloud_include_playtime,
        include_lua_manifests: settings.cloud_include_lua_manifests,
    };
    evaluate_sync_guards(
        app_id,
        CloudSyncDirection::Restore,
        scope,
        allow_steam_kill,
        false,
        is_steam_running(),
    )
    .map_err(|(_, err)| err)?;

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

        let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
        let cfg = LudusaviConfig {
            backup_path: staging_saves.clone(),
            format: LudusaviBackupFormat::Zip,
            redirects,
            steam_root: Some(steam_root.to_path_buf()),
        };
        write_config_yaml(&ludusavi_cfg_dir, &cfg)?;

        let mut ludusavi =
            LudusaviAdapter::new(ludusavi_exe, ludusavi_cfg_dir, SystemProcessRunner);
        let game_name = remote_meta
            .as_ref()
            .and_then(|m| m.ludusavi_game_name.clone())
            .or_else(|| ludusavi.find_by_steam_id(app_id).ok().flatten());

        if let Some(name) = game_name {
            ludusavi.set_skip_manifest_update(true);
            let game_staging_dir = staging_saves.join(&name);
            fs::create_dir_all(&game_staging_dir).map_err(|e| {
                CloudError::Io(format!("create {}: {e}", game_staging_dir.display()))
            })?;
            let mut progress_cb = |p: CloudTransferProgress| emit_progress(app, p);
            rclone.sync_dir(
                &format!("{remote_base}/saves/{name}"),
                &game_staging_dir.to_string_lossy(),
                Some(app_id),
                Some(&mut progress_cb),
            )?;
            ludusavi.restore(&name, false)?;

            let synced_sha = remote_meta
                .as_ref()
                .map(|m| m.content_sha256.clone())
                .unwrap_or_else(|| hash_directory_contents(&game_staging_dir).unwrap_or_default());
            record_sync_checkpoint(
                &mut sync_state,
                app_id,
                Some(name),
                synced_sha,
                now,
                CloudSyncDirection::Restore,
            );
            save_state(&state_dir, &sync_state)?;
        }
    }

    let app_stage = staging_aether.join("apps").join(app_id.to_string());
    if scope.include_lua_manifests {
        let lua_stage = app_stage.join("lua");
        let manifests_stage = app_stage.join("manifests");
        let _ = rclone.sync_dir(
            &format!("{remote_base}/aether/apps/{app_id}/lua"),
            &lua_stage.to_string_lossy(),
            Some(app_id),
            None,
        );
        let _ = rclone.sync_dir(
            &format!("{remote_base}/aether/apps/{app_id}/manifests"),
            &manifests_stage.to_string_lossy(),
            Some(app_id),
            None,
        );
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
        }
    }

    if scope.include_achievements {
        if let Some(target_acc) = account_id {
            let ach_stage = app_stage.join("achievements");
            let _ = rclone.sync_dir(
                &format!("{remote_base}/aether/apps/{app_id}/achievements"),
                &ach_stage.to_string_lossy(),
                Some(app_id),
                None,
            );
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
                        break;
                    }
                }
            }
        }
    }

    if scope.include_playtime {
        if let Some(target_acc) = account_id {
            let pt_stage = staging_aether.join("playtime");
            let _ = rclone.sync_dir(
                &format!("{remote_base}/aether/playtime"),
                &pt_stage.to_string_lossy(),
                Some(app_id),
                None,
            );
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
                        break;
                    }
                }
            }
        }
    }

    Ok(SyncRunResult {
        app_id,
        phase: AppSyncPhase::Synced,
        direction: CloudSyncDirection::Restore,
        conflict: None,
        synced_at: Some(now),
        message: "Cloud restore completed.".to_string(),
    })
}
