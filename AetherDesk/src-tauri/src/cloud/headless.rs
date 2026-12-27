//! Headless `--cloud-sync-app <app_id>` CLI entry point invoked by `AetherDLL`
//! when a managed game exits.
//!
//! Runs before Tauri's single-instance guard so auto-sync works even when
//! AetherDesk's GUI is closed (or while it is open, serialized via
//! `CloudProcessLock`). Performs backup + upload only, never automatic restore,
//! and stops cleanly on `Conflict`.

use crate::cloud::engine::SyncRunResult;
use crate::cloud::lock::CloudProcessLock;
use crate::cloud::service::{run_backup_game_core, BackupRunOptions};
use crate::cloud::state::load_or_init_state;
use crate::cloud::types::{AppSyncPhase, CloudError};
use crate::core::paths::LocalAppPaths;
use crate::core::settings::AppSettings;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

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

fn map_backup_result_for_headless(app_id: u32, result: &SyncRunResult) -> Result<(), CloudError> {
    if result.phase == AppSyncPhase::Conflict {
        return Err(CloudError::Conflict(format!(
            "Remote save diverged for app {app_id}; manual resolution required."
        )));
    }
    Ok(())
}

fn run_upload_only_sync(settings: &AppSettings, app_id: u32) -> Result<(), CloudError> {
    let sync_state = load_or_init_state(&LocalAppPaths::state_dir())?;
    if sync_state.apps.get(&app_id).is_some_and(|s| s.excluded) {
        crate::desk_log_info!(
            "cloud",
            "Headless sync skipped for app {}: game is excluded from backup.",
            app_id
        );
        return Ok(());
    }

    let result = run_backup_game_core(
        Path::new(&settings.steam_path),
        settings,
        app_id,
        BackupRunOptions {
            skip_manifest_update: true,
            skip_sync_guards: true,
            ..Default::default()
        },
        None,
        None,
    )?;
    map_backup_result_for_headless(app_id, &result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::types::{CloudSyncDirection, SavePathSource};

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

    #[test]
    fn map_backup_result_for_headless_maps_synced_and_conflict() {
        let base = SyncRunResult {
            app_id: 620,
            phase: AppSyncPhase::Synced,
            direction: CloudSyncDirection::Backup,
            conflict: None,
            synced_at: Some(1_700_000_000),
            message: "ok".to_string(),
            saves_synced: true,
            artifacts_synced: false,
            save_source: SavePathSource::Ludusavi,
        };
        assert!(map_backup_result_for_headless(620, &base).is_ok());

        let conflict = SyncRunResult {
            phase: AppSyncPhase::Conflict,
            ..base
        };
        assert!(matches!(
            map_backup_result_for_headless(620, &conflict),
            Err(CloudError::Conflict(_))
        ));
    }
}
