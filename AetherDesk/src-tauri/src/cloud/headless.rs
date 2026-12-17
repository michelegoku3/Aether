//! Headless `--cloud-sync-app <app_id>` CLI entry point invoked by `AetherDLL`
//! when a managed game exits.
//!
//! Runs before Tauri's single-instance guard so auto-sync works even when
//! AetherDesk's GUI is closed (or while it is open, serialized via
//! `CloudProcessLock`). Performs backup + upload only, never automatic restore,
//! and stops cleanly on `Conflict`.

use crate::cloud::archive::{
    fetch_remote_index, pack_dir_to_zip, read_local_save_info, upsert_remote_index_entry,
    write_local_save_backup, LOCAL_SAVES_ARCHIVE_NAME,
};
use crate::cloud::artifacts::{
    collect_app_artifacts, stage_collected_artifacts, ArtifactSyncOptions,
};
use crate::cloud::engine::{
    detect_save_conflict, dir_has_files, record_artifact_sync_checkpoint, record_pending_conflict,
    record_save_source, record_sync_checkpoint, summarize_directory_contents, LocalSaveSnapshot,
};
use crate::cloud::lock::CloudProcessLock;
use crate::cloud::ludusavi::{
    write_config_yaml, LudusaviAdapter, LudusaviBackupFormat, LudusaviConfig,
};
use crate::cloud::rclone::{remote_spec, RcloneAdapter};
use crate::cloud::runner::SystemProcessRunner;
use crate::cloud::save_paths::{resolve_save_target_with_finder, WindowsPathEnv};
use crate::cloud::state::{current_machine_name, load_or_init_state, save_state};
use crate::cloud::types::{CloudError, CloudSyncDirection, SaveMachineMeta};
use crate::core::paths::LocalAppPaths;
use crate::core::settings::AppSettings;
use crate::external_tools::catalog::{inspect_status, ExternalToolId, ExternalToolState};
use crate::steam::appinfo::read_app_ufs_config;
use crate::steam::library::SteamLibraryScanner;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EXIT_FLUSH_COOLDOWN: Duration = Duration::from_secs(4);
const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Parses `--cloud-sync-app <app_id>` from CLI arguments.
///
/// - Returns `None` when the flag is absent.
/// - Returns `Some(Err(..))` when the value is missing, non-numeric, or `0`.
/// - Returns `Some(Ok(app_id))` for a valid positive Steam AppID.
pub fn parse_cloud_sync_app_arg<I, S>(args: I) -> Option<Result<u32, String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let pos = items.iter().position(|arg| arg == "--cloud-sync-app")?;
    let Some(raw_id) = items.get(pos + 1) else {
        return Some(Err(
            "--cloud-sync-app requires a positive numeric Steam AppID.".to_string(),
        ));
    };
    match raw_id.trim().parse::<u32>() {
        Ok(id) if id > 0 => Some(Ok(id)),
        _ => Some(Err(format!(
            "Invalid --cloud-sync-app value '{raw_id}': expected positive integer AppID."
        ))),
    }
}

fn load_settings_headless() -> AppSettings {
    let settings_path = LocalAppPaths::config_dir().join("settings.json");
    fs::read_to_string(&settings_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<AppSettings>(&raw).ok())
        .unwrap_or_default()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Runs a headless upload-only cloud backup for `app_id` and returns a process exit code.
pub fn run_headless_cloud_sync(app_id: u32) -> i32 {
    crate::core::logger::init_at(&LocalAppPaths::install_root());
    let settings = load_settings_headless();
    if !settings.cloud_auto_sync_on_exit {
        crate::desk_log_info!(
            "cloud",
            "Headless sync skipped for app {}: auto-backup on game exit is disabled.",
            app_id
        );
        return 0;
    }

    // Allow the exiting game process to finish flushing save files to disk.
    thread::sleep(EXIT_FLUSH_COOLDOWN);

    let state_dir = LocalAppPaths::state_dir();
    let _process_lock = match CloudProcessLock::acquire_with_timeout(&state_dir, LOCK_WAIT_TIMEOUT)
    {
        Ok(guard) => guard,
        Err(err) => {
            crate::desk_log_warn!(
                "cloud",
                "Headless sync lock error for app {}: {}",
                app_id,
                err
            );
            return 1;
        }
    };

    match run_upload_only_sync(&settings, app_id) {
        Ok(()) => {
            crate::desk_log_info!("cloud", "Headless sync completed for app {}.", app_id);
            0
        }
        Err(CloudError::Conflict(detail)) => {
            crate::desk_log_warn!(
                "cloud",
                "Headless sync paused on conflict for app {}: {}",
                app_id,
                detail
            );
            0
        }
        Err(err) => {
            crate::desk_log_error!("cloud", "Headless sync failed for app {}: {}", app_id, err);
            1
        }
    }
}

fn run_upload_only_sync(settings: &AppSettings, app_id: u32) -> Result<(), CloudError> {
    let has_cloud = !settings.cloud_provider.trim().is_empty();
    let ludusavi_status = inspect_status(ExternalToolId::Ludusavi);
    if settings.cloud_include_saves && ludusavi_status.state != ExternalToolState::Ready {
        return Err(CloudError::ToolUnavailable {
            tool: "ludusavi".to_string(),
            detail: format!("Ludusavi is {:?}.", ludusavi_status.state),
        });
    }
    let rclone = if has_cloud {
        let rclone_status = inspect_status(ExternalToolId::Rclone);
        if rclone_status.state != ExternalToolState::Ready {
            return Err(CloudError::ToolUnavailable {
                tool: "rclone".to_string(),
                detail: format!("rclone is {:?}.", rclone_status.state),
            });
        }
        Some(
            RcloneAdapter::new(
                LocalAppPaths::rclone_dir().join("rclone.exe"),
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
    if sync_state.apps.get(&app_id).is_some_and(|s| s.excluded) {
        crate::desk_log_info!(
            "cloud",
            "Headless sync skipped for app {}: game is excluded from backup.",
            app_id
        );
        return Ok(());
    }

    let remote_base = remote_spec(&settings.cloud_remote_name, &settings.cloud_remote_path);
    let now = now_secs();
    let mut saves_synced = false;
    let mut resolved_game_name: Option<String> = None;

    let steam_root = Path::new(&settings.steam_path);
    let account_id = crate::steam::loginusers::detect_active_steam_id(steam_root)
        .map(|(id, _)| id)
        .or_else(|| {
            crate::steam::loginusers::read_accounts(steam_root)
                .into_iter()
                .next()
                .map(|a| a.steam_id)
        })
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(|steam64| steam64.checked_sub(76_561_197_960_265_728))
        .and_then(|id| u32::try_from(id).ok())
        .filter(|&v| v != 0);
    let install_dir = SteamLibraryScanner::new(steam_root)
        .install_projection()
        .remove(&app_id)
        .filter(|e| !e.library_path.is_empty() && !e.install_dir.is_empty())
        .map(|e| {
            PathBuf::from(e.library_path)
                .join("steamapps")
                .join("common")
                .join(e.install_dir)
        });

    if settings.cloud_include_saves {
        let ludusavi_cfg_dir = LocalAppPaths::cloud_ludusavi_config_dir();
        let base_cfg = LudusaviConfig {
            backup_path: staging_saves.clone(),
            format: LudusaviBackupFormat::Zip,
            redirects: Vec::new(),
            steam_root: Some(steam_root.to_path_buf()),
            custom_games: Vec::new(),
        };
        write_config_yaml(&ludusavi_cfg_dir, &base_cfg)?;

        let mut ludusavi = LudusaviAdapter::new(
            LocalAppPaths::ludusavi_dir().join("ludusavi.exe"),
            ludusavi_cfg_dir.clone(),
            SystemProcessRunner,
        );
        let custom_paths = sync_state
            .apps
            .get(&app_id)
            .map(|s| s.custom_save_paths.clone())
            .unwrap_or_default();
        let ufs_cfg = read_app_ufs_config(steam_root, app_id);
        let path_env = WindowsPathEnv::from_system(
            steam_root,
            account_id.map(|id| id.to_string()),
            install_dir,
        );
        let target = resolve_save_target_with_finder(
            app_id,
            &custom_paths,
            ufs_cfg.as_ref(),
            &path_env,
            |id| ludusavi.find_by_steam_id(id),
        )?;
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
                "Headless Ludusavi backup for app {app_id} ({game_name}): source={:?}, processed_games={}, processed_bytes={}, custom_files={:?}",
                target.source,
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
                    source_steam_root: settings.steam_path.clone(),
                    source_account_id: account_id.map(|id| id.to_string()),
                    updated_at: now,
                    content_sha256: local_sha.clone(),
                    machine_id: sync_state.machine_id.clone(),
                    save_source: target.source,
                    custom_save_paths: target.custom_files,
                    machine_name: Some(machine_name.clone()),
                    file_count: Some(local_file_count),
                    total_bytes: Some(local_total_bytes),
                    game_name: Some(game_name.clone()),
                    has_aether_artifacts: true,
                    aether_sha256: None,
                };

                if !local_unchanged {
                    write_local_save_backup(&local_saves_dir, &game_staging_dir, &meta)?;
                }

                if let Some(ref rc) = rclone {
                    let remote_meta = fetch_remote_index(rc, &remote_base, &staging_root)?
                        .apps
                        .remove(&app_id);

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
                        record_pending_conflict(&mut sync_state, conflict);
                        save_state(&state_dir, &sync_state)?;
                        return Err(CloudError::Conflict(format!(
                            "Remote save diverged for app {app_id}; manual resolution required."
                        )));
                    }

                    let remote_matches = remote_meta
                        .as_ref()
                        .is_some_and(|rm| rm.content_sha256 == local_sha);
                    if !remote_matches {
                        let local_zip = local_saves_dir.join(LOCAL_SAVES_ARCHIVE_NAME);
                        rc.copy_file(
                            &local_zip.to_string_lossy(),
                            &format!("{remote_base}/games/{app_id}/saves.zip"),
                        )?;
                        upsert_remote_index_entry(rc, &remote_base, &staging_root, meta)?;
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
                    "Headless sync: no local saves found for app {app_id} ({game_name}, source={:?}); skipping saves upload.",
                    target.source
                );
            }
        } else {
            crate::desk_log_info!(
                "cloud",
                "Headless sync: no save paths discovered for app {app_id}; syncing Aether artifacts only."
            );
        }
    }

    if let Some(ref rc) = rclone {
        let opts = ArtifactSyncOptions {
            include_achievements: settings.cloud_include_achievements,
            include_playtime: settings.cloud_include_playtime,
            include_lua_manifests: settings.cloud_include_lua_manifests,
        };
        let collected = collect_app_artifacts(&data_root, app_id, None, opts);
        let staged = stage_collected_artifacts(&collected, &staging_aether, app_id)?;
        if staged > 0 {
            let app_stage_dir = staging_aether.join("apps").join(app_id.to_string());
            if dir_has_files(&app_stage_dir) {
                let aether_zip = staging_root.join(format!("headless_aether_{app_id}.zip"));
                pack_dir_to_zip(&app_stage_dir, &aether_zip)?;
                rc.copy_file(
                    &aether_zip.to_string_lossy(),
                    &format!("{remote_base}/games/{app_id}/aether.zip"),
                )?;
                let _ = fs::remove_file(&aether_zip);
            }
            let pt_dir = staging_aether.join("playtime");
            if dir_has_files(&pt_dir) {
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
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cloud_sync_app_arg_variants() {
        assert_eq!(parse_cloud_sync_app_arg(["AetherDesk.exe"]), None);
        assert_eq!(
            parse_cloud_sync_app_arg(["AetherDesk.exe", "--cloud-sync-app", "620"]),
            Some(Ok(620))
        );
        assert!(matches!(
            parse_cloud_sync_app_arg(["AetherDesk.exe", "--cloud-sync-app"]),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_cloud_sync_app_arg(["AetherDesk.exe", "--cloud-sync-app", "abc"]),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_cloud_sync_app_arg(["AetherDesk.exe", "--cloud-sync-app", "0"]),
            Some(Err(_))
        ));
    }
}
