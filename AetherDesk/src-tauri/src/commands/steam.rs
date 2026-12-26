use super::{command_steam_path, configured_steam_path};
use crate::core::settings::load_settings;
use crate::steam::resolve::{normalize_steam_path, resolve_steam_path};
use crate::steam::update_guard::SteamUpdateGuard;
use crate::updater::dll::DllInstaller;
use crate::util::dialog::file_path_to_string;
use crate::util::validation::validate_steam_path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::Emitter;
use tauri_plugin_dialog::DialogExt;

static OFFLINE_REPAIR_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

struct OfflineRepairGuard;

impl OfflineRepairGuard {
    fn acquire() -> Result<Self, String> {
        if OFFLINE_REPAIR_IN_PROGRESS
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(
                "Another Steam repair is already in progress. Wait for it to finish.".to_string(),
            );
        }
        Ok(Self)
    }
}

impl Drop for OfflineRepairGuard {
    fn drop(&mut self) {
        OFFLINE_REPAIR_IN_PROGRESS.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameUpdateStateRepairReport {
    pub app_id: u32,
    pub files_updated: usize,
    pub steam_restarted: bool,
    pub message: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameDownloadStagingRepairReport {
    pub app_id: u32,
    pub dirs_removed: usize,
    pub files_removed: usize,
    pub steam_restarted: bool,
    pub message: String,
}

/// Runs a filesystem repair that requires Steam to be quiescent: verifies no
/// updater/concurrent repair is active, runs `preflight` before closing Steam,
/// shuts Steam down cleanly, executes `repair_fn` on disk, and relaunches Steam
/// if it was running.
async fn run_offline_steam_repair<T, P, F>(
    app: tauri::AppHandle,
    action_name: &'static str,
    preflight: P,
    repair_fn: F,
) -> Result<(T, bool), String>
where
    T: Send + 'static,
    P: FnOnce(&str) -> Result<(), String> + Send + 'static,
    F: FnOnce(&str) -> Result<T, String> + Send + 'static,
{
    ensure_no_active_update(action_name)?;
    let steam_path = command_steam_path(&app)?;
    let steam_dir = PathBuf::from(&steam_path);

    tokio::task::spawn_blocking(move || {
        use crate::core::steam_process::ShutdownOutcome;

        let _guard = OfflineRepairGuard::acquire()?;
        preflight(&steam_path)?;

        crate::desk_log_info!(
            "repair",
            "{}: shutting down Steam before applying offline repair",
            action_name
        );
        let outcome = crate::core::steam_process::shutdown_steam_for_restart(&steam_dir);
        let was_running = outcome != ShutdownOutcome::NotRunning;
        if was_running {
            crate::core::steam_monitor::mark(false);
        }
        if !outcome.may_spawn() {
            crate::desk_log_error!(
                "repair",
                "{}: Steam family still present after shutdown budget; aborting without modifying files",
                action_name
            );
            if !crate::core::elevation::is_elevated() {
                return Err(
                    "Steam did not close in time. Close Steam manually, or restart AetherDesk as Administrator if Steam is running elevated."
                        .to_string(),
                );
            }
            return Err("Steam did not close in time. Close Steam and try again.".to_string());
        }

        let repair_result = repair_fn(&steam_path);

        let mut steam_restarted = false;
        if was_running {
            match crate::core::steam_process::spawn_steam(&steam_dir) {
                Ok(exe) => {
                    crate::core::steam_monitor::mark(true);
                    steam_restarted = true;
                    crate::desk_log_info!(
                        "repair",
                        "{}: relaunched Steam ({})",
                        action_name,
                        exe.display()
                    );
                }
                Err(e) => {
                    crate::desk_log_warn!(
                        "repair",
                        "{}: failed to relaunch Steam after repair: {}",
                        action_name,
                        e
                    );
                }
            }
        } else {
            crate::desk_log_info!(
                "repair",
                "{}: Steam was not running; leaving it closed after repair",
                action_name
            );
        }

        repair_result.map(|value| (value, steam_restarted))
    })
    .await
    .map_err(|e| format!("{action_name} task failed: {e}"))?
}

/// Resets a game's `appmanifest_<appId>.acf` update state (`StateFlags = 6`,
/// `TargetBuildID = 0`) while Steam is closed so Steam re-evaluates the app as
/// update-required instead of staying stuck on PLAY.
#[tauri::command]
pub async fn reset_game_update_state(
    app: tauri::AppHandle,
    app_id: u32,
) -> Result<GameUpdateStateRepairReport, String> {
    use crate::steam::acf::SteamAcfEditor;

    let (resets, steam_restarted) = run_offline_steam_repair(
        app,
        "reset_game_update_state",
        move |steam_path| {
            let paths = SteamAcfEditor::find_app_acf_paths(steam_path, app_id);
            if paths.is_empty() {
                return Err(format!(
                    "App {app_id} is not installed in Steam (no appmanifest_{app_id}.acf found)."
                ));
            }
            Ok(())
        },
        move |steam_path| {
            let paths = SteamAcfEditor::find_app_acf_paths(steam_path, app_id);
            if paths.is_empty() {
                return Err(format!(
                    "App {app_id} manifest disappeared after Steam closed."
                ));
            }
            let mut results = Vec::new();
            for acf_path in paths {
                let library = acf_path
                    .parent()
                    .and_then(|p| p.parent())
                    .ok_or_else(|| format!("Invalid appmanifest path: {}", acf_path.display()))?;
                let reset = SteamAcfEditor::for_app(library, app_id)
                    .reset_stuck_update_state(app_id)?;
                crate::desk_log_info!(
                    "repair",
                    "reset_game_update_state: app={} path='{}' StateFlags {:?}->6 TargetBuildID {:?}->0 changed={}",
                    app_id,
                    reset.acf_path.display(),
                    reset.previous_state_flags,
                    reset.previous_target_build_id,
                    reset.changed
                );
                results.push(reset);
            }
            Ok(results)
        },
    )
    .await?;

    let files_updated = resets.iter().filter(|r| r.changed).count();
    let suffix = if steam_restarted {
        " Steam is restarting."
    } else {
        " Start Steam to see the update."
    };
    let message = if files_updated > 0 {
        format!("Reset Steam update state for app {app_id}.{suffix}")
    } else {
        format!("Steam update state for app {app_id} was already flagged for update.{suffix}")
    };

    Ok(GameUpdateStateRepairReport {
        app_id,
        files_updated,
        steam_restarted,
        message,
    })
}

/// Removes stale Steam download/staging folders and patch files for `app_id`
/// across all Steam libraries while Steam is closed.
#[tauri::command]
pub async fn clear_game_download_staging(
    app: tauri::AppHandle,
    app_id: u32,
) -> Result<GameDownloadStagingRepairReport, String> {
    let (stats, steam_restarted) = run_offline_steam_repair(
        app,
        "clear_game_download_staging",
        move |_| Ok(()),
        move |steam_path| {
            let stats = crate::steam::acf::clear_download_staging_for_app(steam_path, app_id)?;
            crate::desk_log_info!(
                "repair",
                "clear_game_download_staging: app={} dirs_removed={} files_removed={}",
                app_id,
                stats.dirs_removed,
                stats.files_removed
            );
            Ok(stats)
        },
    )
    .await?;

    let suffix = if steam_restarted {
        " Steam is restarting."
    } else {
        ""
    };
    let message = if stats.dirs_removed == 0 && stats.files_removed == 0 {
        format!("No stuck download staging files were found for app {app_id}.{suffix}")
    } else {
        format!(
            "Cleared {} staging folder(s) and {} patch file(s) for app {app_id}.{suffix}",
            stats.dirs_removed, stats.files_removed
        )
    };

    Ok(GameDownloadStagingRepairReport {
        app_id,
        dirs_removed: stats.dirs_removed,
        files_removed: stats.files_removed,
        steam_restarted,
        message,
    })
}

/// Returns `Err` when a Steam client sync, AetherDesk update, or AetherDLL
/// operation is currently running so concurrent commands cannot corrupt files.
pub(crate) fn ensure_no_active_update(op_name: &str) -> Result<(), String> {
    let active = if crate::steam::downgrade::is_in_progress() {
        Some("a Steam client update/downgrade")
    } else if crate::updater::desk::is_update_in_flight() {
        Some("an AetherDesk update")
    } else if crate::commands::aether_dll::is_dll_op_in_flight() {
        Some("an AetherDLL operation")
    } else {
        None
    };

    if let Some(label) = active {
        crate::desk_log_warn!(
            "lifecycle",
            "Refusing {} while {} is in progress",
            op_name,
            label
        );
        return Err(format!(
            "Cannot run {op_name} while {label} is in progress. Wait for it to finish first."
        ));
    }
    Ok(())
}

#[tauri::command]
pub fn start_steam(app: tauri::AppHandle) -> Result<String, String> {
    ensure_no_active_update("start_steam")?;
    crate::core::logger::reset_session_dedup();
    let settings = load_settings(&app);
    let steam_dir = std::path::PathBuf::from(&settings.steam_path);

    // Start = spawn ONLY: when Steam is already running (monitor state,
    // O(1)) it is a documented no-op — it never kills anything.
    if crate::core::steam_monitor::is_steam_running() {
        crate::desk_log_info!("lifecycle", "start_steam: Steam already running, no-op");
        crate::core::steam_monitor::mark(true);
        return Ok("Steam is already running.".to_string());
    }

    crate::desk_log_info!(
        "lifecycle",
        "start_steam: launching Steam from {}",
        steam_dir.display()
    );
    let exe = crate::core::steam_process::spawn_steam(&steam_dir)?;
    crate::core::steam_monitor::mark(true);
    crate::desk_log_info!("lifecycle", "start_steam: spawned {}", exe.display());
    Ok("Steam is starting.".to_string())
}

#[tauri::command]
pub async fn restart_steam(app: tauri::AppHandle) -> Result<String, String> {
    ensure_no_active_update("restart_steam")?;
    crate::core::logger::reset_session_dedup();
    crate::desk_log_info!(
        "lifecycle",
        "restart_steam: requested. Resetting AetherDesk session deduplication set."
    );

    let settings = load_settings(&app);
    let steam_dir = std::path::PathBuf::from(&settings.steam_path);

    // Run shutdown + spawn on the blocking pool so Tauri's main thread never
    // stalls while waiting for Steam and its web helpers to exit.
    tokio::task::spawn_blocking(move || {
        use crate::core::steam_process::ShutdownOutcome;

        let outcome = crate::core::steam_process::shutdown_steam_for_restart(&steam_dir);
        if outcome != ShutdownOutcome::NotRunning {
            crate::core::steam_monitor::mark(false);
        }
        if !outcome.may_spawn() {
            crate::desk_log_error!(
                "lifecycle",
                "restart_steam: Steam family still present after shutdown budget; refusing to spawn a second client"
            );
            if !crate::core::elevation::is_elevated() {
                return Err(
                    "Steam did not close in time. Close Steam manually, or restart AetherDesk as Administrator if Steam is running elevated."
                        .to_string(),
                );
            }
            return Err("Steam did not close in time. Close Steam and try again.".to_string());
        }
        match outcome {
            ShutdownOutcome::ExitedGracefully => crate::desk_log_info!(
                "lifecycle",
                "restart_steam: Steam family exited gracefully, relaunching"
            ),
            ShutdownOutcome::KilledAndExited => crate::desk_log_info!(
                "lifecycle",
                "restart_steam: Steam family force-closed, relaunching"
            ),
            ShutdownOutcome::NotRunning => crate::desk_log_info!(
                "lifecycle",
                "restart_steam: Steam was not running, just starting"
            ),
            ShutdownOutcome::TimedOut => unreachable!(),
        }

        let exe = crate::core::steam_process::spawn_steam(&steam_dir)?;
        // Spawn succeeded: anticipate the state for the UI (the monitor poller
        // corrects it on the next scan if the downstream spawn failed).
        crate::core::steam_monitor::mark(true);
        crate::desk_log_info!("lifecycle", "restart_steam: spawned {}", exe.display());
        Ok("Steam is restarting.".to_string())
    })
    .await
    .map_err(|e| format!("Steam restart task failed: {e}"))?
}

#[tauri::command]
pub fn is_dll_installed(app: tauri::AppHandle) -> Result<bool, String> {
    // State read: with no configured path the answer is "not installed",
    // not an error.
    let steam_path = configured_steam_path(&app).unwrap_or_default();
    if steam_path.trim().is_empty() {
        return Ok(false);
    }
    Ok(DllInstaller::new(&steam_path).verify_installation())
}

/// "Steam running" state read from the shared monitor (core::steam_monitor):
/// O(1), no process scan in here. The UI also subscribes to the
/// `steam://runtime-state` event for real-time updates.
#[tauri::command]
pub fn is_steam_running() -> bool {
    crate::core::steam_monitor::is_steam_running()
}

/// Fresh "Steam running" scan for the close-Steam confirmation popup.
///
/// The cached monitor can be up to a second stale, and this answer decides
/// whether the destructive Steam commands would refuse right now, so it uses
/// its own snapshot. Only a click calls it: the scan stays off the hot path.
#[tauri::command]
pub fn probe_steam_running() -> bool {
    crate::core::steam_process::is_steam_running_fresh()
}

#[tauri::command]
pub fn is_steam_blocked(app: tauri::AppHandle) -> Result<bool, String> {
    let steam_path = configured_steam_path(&app).unwrap_or_default();
    if steam_path.trim().is_empty() {
        return Ok(false);
    }
    SteamUpdateGuard::new(steam_path).is_blocked()
}

#[tauri::command]
pub async fn check_steam_client_update(
    app: tauri::AppHandle,
    force_refresh: Option<bool>,
) -> Result<crate::steam::update_advisory::SteamUpdateAdvisory, String> {
    let steam_path = configured_steam_path(&app).unwrap_or_default();
    if steam_path.trim().is_empty() {
        return Ok(crate::steam::update_advisory::SteamUpdateAdvisory::unknown());
    }
    Ok(crate::steam::update_advisory::check_steam_client_advisory(
        &steam_path,
        force_refresh.unwrap_or(false),
    )
    .await)
}

/// Steam must not be running while Aether rewrites or removes its bootstrapper
/// config. The gate refuses without the user's YES from the "Close Steam?"
/// popup, so a stale or hostile client can never make AetherDesk terminate
/// anything silently.
const STEAM_UPDATE_RUNNING_ERROR: &str =
    "Steam is currently running. Close Steam completely before changing the Steam update block.";

fn ensure_update_block_steam_closed(
    steam_path: &str,
    allow_steam_kill: bool,
) -> Result<(), String> {
    crate::core::steam_process::ensure_steam_closed_with_message(
        std::path::Path::new(steam_path),
        allow_steam_kill,
        STEAM_UPDATE_RUNNING_ERROR,
        "a Steam update-block change",
    )
    .map_err(|error| {
        crate::desk_log_warn!("steam", "Steam update-block change aborted: {}", error);
        error
    })
}

/// Blocks Steam client updates by writing `BootStrapperInhibitAll=Enable` into
/// `<Steam>\steam.cfg`. Runs on the blocking pool: with the user's consent the
/// gate terminates Steam and waits for its whole process family to exit.
#[tauri::command]
pub async fn block_steam_updates(
    app: tauri::AppHandle,
    allow_steam_kill: bool,
) -> Result<String, String> {
    ensure_no_active_update("block_steam_updates")?;
    // Write into the Steam folder: strict validation, readable error.
    let steam_path = command_steam_path(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        crate::desk_log_info!(
            "steam",
            "Block Steam updates requested (allowSteamKill={}, dir='{}')",
            allow_steam_kill,
            steam_path
        );
        ensure_update_block_steam_closed(&steam_path, allow_steam_kill)?;

        let guard = SteamUpdateGuard::new(steam_path.as_str());
        let cfg_path = guard.config_path();
        crate::desk_log_info!(
            "steam",
            "Writing '{}' through a temp file + rename (previous file present={})",
            cfg_path.display(),
            cfg_path.exists()
        );
        guard.block_updates()?;
        crate::desk_log_info!(
            "steam",
            "steam.cfg written; is_blocked()={}",
            guard.is_blocked()?
        );
        Ok("Steam updates are now blocked.".to_string())
    })
    .await
    .map_err(|error| format!("Steam update block task failed to run: {error}"))?
}

/// Re-enables Steam client updates by deleting `<Steam>\steam.cfg`.
///
/// Deleting is deliberate: an absent file is the state Steam reads as "not
/// blocked", and it cannot be left truncated or malformed by a half-finished
/// write. Nothing is restarted afterwards; Steam applies the change at its next
/// start, which is why the message tells the user to open it.
#[tauri::command]
pub async fn unblock_steam_updates(
    app: tauri::AppHandle,
    allow_steam_kill: bool,
) -> Result<String, String> {
    ensure_no_active_update("unblock_steam_updates")?;
    let steam_path = command_steam_path(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        crate::desk_log_info!(
            "steam",
            "Unblock Steam updates requested (allowSteamKill={}, dir='{}')",
            allow_steam_kill,
            steam_path
        );
        ensure_update_block_steam_closed(&steam_path, allow_steam_kill)?;

        let guard = SteamUpdateGuard::new(steam_path.as_str());
        let cfg_path = guard.config_path();
        crate::desk_log_info!(
            "steam",
            "Deleting '{}' (present={}); an absent file is what resumes client updates",
            cfg_path.display(),
            cfg_path.exists()
        );
        guard.unblock_updates()?;
        crate::desk_log_info!(
            "steam",
            "steam.cfg removal finished; is_blocked()={}",
            guard.is_blocked()?
        );
        Ok("Steam updates are now unblocked.".to_string())
    })
    .await
    .map_err(|error| format!("Steam update unblock task failed to run: {error}"))?
}

/// Downgrades the Windows x64 Steam client to the approved Stable build
/// published in `MigoReleases/state/steam_update.json`, freezes client updates,
/// and restarts Steam.
#[tauri::command]
pub async fn downgrade_steam_client(
    app: tauri::AppHandle,
    allow_steam_kill: bool,
) -> Result<String, String> {
    if crate::updater::desk::is_update_in_flight() {
        crate::desk_log_warn!(
            "steam_sync",
            "Refusing downgrade_steam_client while an AetherDesk update is in progress"
        );
        return Err(
            "An AetherDesk update is in progress. Wait for it to finish first.".to_string(),
        );
    }
    if crate::commands::aether_dll::is_dll_op_in_flight() {
        crate::desk_log_warn!(
            "steam_sync",
            "Refusing downgrade_steam_client while an AetherDLL operation is in progress"
        );
        return Err(
            "An AetherDLL operation is in progress. Wait for it to finish first.".to_string(),
        );
    }
    let steam_path = command_steam_path(&app)?;
    let app_handle = app.clone();
    crate::steam::downgrade::run_steam_downgrade(&steam_path, allow_steam_kill, move |progress| {
        let _ = app_handle.emit(
            crate::steam::downgrade::STEAM_DOWNGRADE_PROGRESS_EVENT,
            progress,
        );
    })
    .await
}

// UTC `YYYYmmdd-HHmmss`, the only date code this crate needs: backup names sort
// chronologically and two repairs in the same second cannot silently collide.
fn backup_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let of_day = seconds.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days, offset to the Unix epoch.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096).div_euclid(365);
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2).div_euclid(153);
    let day = doy - (153 * mp + 2).div_euclid(5) + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        of_day / 3_600,
        (of_day % 3_600) / 60,
        of_day % 60
    )
}

/// What the appinfo cache repair moved where.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfoRepair {
    pub backup_path: String,
    pub bytes: u64,
}

fn dir_total_bytes(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total = total.saturating_add(dir_total_bytes(&path));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn repair_appinfo_cache_in_dir(
    steam_root: &std::path::Path,
    timestamp: &str,
) -> Result<AppInfoRepair, String> {
    let appcache = steam_root.join("appcache");
    let v30_dir = appcache.join("appinfo");
    let v29_file = appcache.join("appinfo.vdf");
    let has_v30 = v30_dir.is_dir();
    let has_v29 = v29_file.is_file();

    if !has_v30 && !has_v29 {
        return Err(format!(
            "Steam's appinfo cache was not found at {} or {}",
            v30_dir.display(),
            v29_file.display()
        ));
    }

    let v30_backup = appcache.join(format!("appinfo.bak-{timestamp}"));
    let v29_backup = appcache.join(format!("appinfo.vdf.bak-{timestamp}"));
    if has_v30 && v30_backup.exists() {
        return Err(format!(
            "A backup already exists at {}; move it away and retry.",
            v30_backup.display()
        ));
    }
    if has_v29 && v29_backup.exists() {
        return Err(format!(
            "A backup already exists at {}; move it away and retry.",
            v29_backup.display()
        ));
    }

    let mut total_bytes = 0u64;
    if has_v30 {
        let dir_bytes = dir_total_bytes(&v30_dir);
        std::fs::rename(&v30_dir, &v30_backup).map_err(|error| {
            format!(
                "Cannot move {} to {}: {error}",
                v30_dir.display(),
                v30_backup.display()
            )
        })?;
        total_bytes = total_bytes.saturating_add(dir_bytes);
        crate::desk_log_info!(
            "steam",
            "Moved Steam appinfo v30 cache directory to '{}' ({} bytes); Steam rebuilds it on the next start.",
            v30_backup.display(),
            dir_bytes
        );
    }

    if has_v29 {
        let file_bytes = std::fs::metadata(&v29_file)
            .map_err(|error| format!("Cannot read {}: {error}", v29_file.display()))?
            .len();
        std::fs::rename(&v29_file, &v29_backup).map_err(|error| {
            format!(
                "Cannot move {} to {}: {error}",
                v29_file.display(),
                v29_backup.display()
            )
        })?;
        total_bytes = total_bytes.saturating_add(file_bytes);
        crate::desk_log_info!(
            "steam",
            "Moved Steam appinfo v29 cache file to '{}' ({} bytes); Steam rebuilds it on the next start.",
            v29_backup.display(),
            file_bytes
        );
    }

    let primary_backup = if has_v30 { v30_backup } else { v29_backup };
    Ok(AppInfoRepair {
        backup_path: primary_backup.to_string_lossy().to_string(),
        bytes: total_bytes,
    })
}

/// Moves Steam's AppInfo cache (`appcache/appinfo/` v30 or `appcache/appinfo.vdf`
/// v29) aside so Steam rebuilds it.
///
/// The cache is what makes Steam list an app it has an AppInfo for; when it is
/// stuck behind a frozen change number, a fresh `.lua` app never appears in the
/// library. Steam rewrites the cache on exit and at startup, so this refuses to
/// run while Steam is open: the rename must happen with the cache quiescent.
#[tauri::command]
pub fn repair_appinfo_cache(app: tauri::AppHandle) -> Result<AppInfoRepair, String> {
    if crate::core::steam_monitor::is_steam_running() {
        return Err("Close Steam before repairing its metadata cache.".to_string());
    }
    let steam_path = command_steam_path(&app)?;
    repair_appinfo_cache_in_dir(std::path::Path::new(&steam_path), &backup_timestamp())
}

/// True when the game is in AetherOnline mode (480 masking + payload).
///
/// Source of truth: `[presence] aetheronline_apps` in aethercore.toml.
#[tauri::command]
pub fn get_aetheronline(app: tauri::AppHandle, app_id: u32) -> Result<bool, String> {
    // exclude wins: otherwise the popup shows Online Aether ACTIVE together
    // with UCO2.
    if aethercore_toml_paths(&app).iter().any(|p| {
        read_mode_apps(p, PresenceMode::Excluded)
            .map(|apps| apps.contains(&app_id))
            .unwrap_or(false)
    }) {
        return Ok(false);
    }
    for path in aethercore_toml_paths(&app) {
        if let Some(apps) = read_mode_apps(&path, PresenceMode::AetherOnline) {
            if apps.contains(&app_id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Enables/disables AetherOnline mode for the game: the marker is
/// `[presence] aetheronline_apps` in aethercore.toml. On enable, the app leaves
/// the other lists (mutual exclusion: 480 masking is a superset of presence
/// alone). Nothing is written to the game's command line.
#[tauri::command]
pub async fn set_aetheronline(
    app: tauri::AppHandle,
    app_id: u32,
    enabled: bool,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let steam_path = load_settings(&app).steam_path;
        validate_steam_path(&steam_path)?;

        if enabled {
            let foreign = crate::commands::online::foreign_for_app(&app, app_id);
            if foreign.ofme {
                return Err(foreign.refuse_online_aether());
            }
            if crate::commands::online::uco2_enabled(app_id) || foreign.uco2 {
                return Err(
                    if foreign.uco2 && !crate::commands::online::uco2_enabled(app_id) {
                        foreign.refuse_online_aether_uco2()
                    } else {
                        "Disable UCO2 first — AetherOnline and UCO2 cannot share a process."
                            .to_string()
                    },
                );
            }
        }

        let marker_active = aethercore_toml_paths(&app).iter().any(|p| {
            read_mode_apps(p, PresenceMode::AetherOnline)
                .map(|apps| apps.contains(&app_id))
                .unwrap_or(false)
        });
        if marker_active == enabled {
            return Ok(if enabled {
                format!("AetherOnline is already enabled for app {app_id}.")
            } else {
                format!("AetherOnline is already disabled for app {app_id}.")
            });
        }

        let choice = if enabled {
            Some(PresenceMode::AetherOnline)
        } else {
            None
        };
        let mut touched = false;
        for path in aethercore_toml_paths(&app) {
            if update_mode_in_toml(&path, app_id, choice)? {
                touched = true;
            }
        }

        crate::desk_log_info!(
            "steam",
            "AetherOnline {} for app {} (marker toml={})",
            if enabled { "enabled" } else { "disabled" },
            app_id,
            touched
        );
        Ok(if enabled {
            format!("AetherOnline enabled for app {app_id} (the game will be masked as Spacewar).")
        } else {
            format!("AetherOnline disabled for app {app_id}.")
        })
    })
    .await
    .map_err(|e| {
        crate::desk_log_error!("steam", "set_aetheronline task failed: {e}");
        "Could not update AetherOnline setting.".to_string()
    })?
}

/// True when the game has an active showonline marker for Aether.
///
/// Source of truth: `[presence] showonline_apps` in aethercore.toml.
#[tauri::command]
pub fn get_aether_showonline(app: tauri::AppHandle, app_id: u32) -> Result<bool, String> {
    for path in aethercore_toml_paths(&app) {
        if let Some(apps) = read_mode_apps(&path, PresenceMode::ShowOnline) {
            if apps.contains(&app_id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Enables/disables the showonline presence for the game: the marker is
/// `showonline_apps` in aethercore.toml (both AetherDesk-managed copies). The
/// DLL re-reads it on every SpawnProcess — no Steam restart needed, and
/// nothing lands on the game's command line.
#[tauri::command]
pub fn set_aether_showonline(
    app: tauri::AppHandle,
    app_id: u32,
    enabled: bool,
) -> Result<String, String> {
    let steam_path = load_settings(&app).steam_path;
    validate_steam_path(&steam_path)?;

    if enabled {
        let foreign = crate::commands::online::foreign_for_app(&app, app_id);
        if foreign.ofme {
            return Err(foreign.refuse_showonline());
        }
        if crate::commands::online::uco2_enabled(app_id) || foreign.uco2 {
            return Err(if foreign.uco2 {
                foreign.refuse_showonline_uco2()
            } else {
                "Disable UCO2 first — Show Online remaps presence to Spacewar and breaks UCO2 invites.".to_string()
            });
        }
    }

    let marker_active = aethercore_toml_paths(&app).iter().any(|p| {
        read_mode_apps(p, PresenceMode::ShowOnline)
            .map(|apps| apps.contains(&app_id))
            .unwrap_or(false)
    });
    if marker_active == enabled {
        return Ok(if enabled {
            format!("Aether showonline is already enabled for app {app_id}.")
        } else {
            format!("Aether showonline is already disabled for app {app_id}.")
        });
    }

    let choice = if enabled {
        Some(PresenceMode::ShowOnline)
    } else {
        None
    };
    let mut touched = false;
    for path in aethercore_toml_paths(&app) {
        if update_mode_in_toml(&path, app_id, choice)? {
            touched = true;
        }
    }

    crate::desk_log_info!(
        "steam",
        "Aether showonline {} for app {} (marker toml={})",
        if enabled { "enabled" } else { "disabled" },
        app_id,
        touched
    );
    Ok(if enabled {
        format!(
            "Aether showonline enabled for app {app_id} (friends will see what you're playing)."
        )
    } else {
        format!("Aether showonline disabled for app {app_id}.")
    })
}

use crate::core::presence_config::{
    aethercore_toml_paths, read_default_mode, read_mode_apps, set_default_mode_in_toml,
    update_mode_in_toml, PresenceMode,
};

/// True when the game is in exclude_apps (hard opt-out: the DLL fully
/// ignores the game, even with leftover argv tokens).
#[tauri::command]
pub fn get_aether_excluded(app: tauri::AppHandle, app_id: u32) -> Result<bool, String> {
    Ok(aethercore_toml_paths(&app).iter().any(|p| {
        read_mode_apps(p, PresenceMode::Excluded)
            .map(|apps| apps.contains(&app_id))
            .unwrap_or(false)
    }))
}

/// Adds/removes the app to/from the exclude_apps list (fully ignored by
/// Aether: no presence, no aetheronline).
#[tauri::command]
pub fn set_aether_excluded(
    app: tauri::AppHandle,
    app_id: u32,
    enabled: bool,
) -> Result<String, String> {
    let choice = if enabled {
        Some(PresenceMode::Excluded)
    } else {
        None
    };
    for path in aethercore_toml_paths(&app) {
        update_mode_in_toml(&path, app_id, choice)?;
    }
    crate::desk_log_info!(
        "steam",
        "Aether exclude {} for app {}",
        if enabled { "enabled" } else { "disabled" },
        app_id
    );
    Ok(if enabled {
        format!("App {app_id} excluded from Aether (hard opt-out; nothing is written to its command line).")
    } else {
        format!("App {app_id} no longer excluded.")
    })
}

/// True when the default policy is `default_mode = "showonline"`: every game
/// shows "now playing" to friends with no per-game configuration.
#[tauri::command]
pub fn get_presence_default_mode(app: tauri::AppHandle) -> Result<bool, String> {
    for path in aethercore_toml_paths(&app) {
        if let Some(v) = read_default_mode(&path) {
            return Ok(v);
        }
    }
    Ok(false)
}

/// Sets the default policy: "showonline" makes presence the
/// norm for every unlisted app; the arrays stay explicit overrides.
///
/// **IPC contract** (`docs/shared_contracts.md` §7): the parameter is named
/// `show_online` so the on-the-wire key is `showOnline` (Tauri 2 converts to
/// lowerCamelCase and accepts no snake_case fallback). The **value** written
/// in `aethercore.toml` stays the string `"showonline"`, which is the domain
/// token also read by AetherDLL (`Settings.cpp`): the two levels must neither
/// be confused nor "aligned".
#[tauri::command]
pub fn set_presence_default_mode(
    app: tauri::AppHandle,
    show_online: bool,
) -> Result<String, String> {
    for path in aethercore_toml_paths(&app) {
        set_default_mode_in_toml(&path, show_online)?;
    }
    crate::desk_log_info!(
        "steam",
        "presence default_mode = {}",
        if show_online { "showonline" } else { "none" }
    );
    Ok(if show_online {
        "Default mode is now showonline: every game (unless excluded/aetheronline) broadcasts what you're playing.".to_string()
    } else {
        "Default mode is now none: only apps explicitly listed get Aether presence.".to_string()
    })
}

/// True when the missing `*.manifest` backups are recopied from
/// `AetherData\backup\<app_id>\lua` into `Steam\depotcache` on every Steam
/// start via `[manifest_cache] restore_on_startup`.
/// Missing key => true (default ON: uninstalling a game wipes depotcache,
/// and Steam no longer serves manifests without authentication).
#[tauri::command]
pub fn get_manifest_restore_enabled(app: tauri::AppHandle) -> Result<bool, String> {
    for path in crate::core::manifest_restore_config::aethercore_toml_paths(&app) {
        if let Some(v) = crate::core::manifest_restore_config::read_manifest_restore_enabled(&path)
        {
            return Ok(v);
        }
    }
    Ok(true)
}

/// Enables/disables the startup refill of `Steam\depotcache` from the local
/// manifest backups. Applies on the next Steam start (the DLL runs the
/// restore once per Steam process, right after injection).
#[tauri::command]
pub fn set_manifest_restore_enabled(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<String, String> {
    for path in crate::core::manifest_restore_config::aethercore_toml_paths(&app) {
        crate::core::manifest_restore_config::set_manifest_restore_enabled_in_toml(&path, enabled)?;
    }
    crate::desk_log_info!(
        "steam",
        "Manifest restore on startup {}",
        if enabled { "enabled" } else { "disabled" }
    );
    Ok(if enabled {
        "Manifest restore enabled: missing .manifest backups will be copied back into Steam depotcache on every Steam start.".to_string()
    } else {
        "Manifest restore disabled: Steam depotcache will no longer be refilled from backups at startup.".to_string()
    })
}

// ---------------------------------------------------------------------------
// Steam installation path: picker, live validation, auto-detection.
// Thin Tauri wrappers over `steam::resolve` (which owns all the logic).
// ---------------------------------------------------------------------------

/// Open the native folder picker for the Steam installation directory.
/// Returns `None` when the user cancels. The dialog starts at the configured
/// path when usable, else at the auto-detected installation, else at the
/// default Program Files location.
#[tauri::command]
pub async fn pick_steam_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let start_dir = pick_steam_folder_start_dir(&app);
    crate::desk_log_info!(
        "steam",
        "Opening Steam folder picker (start dir: {})",
        start_dir.display()
    );

    let picked = app
        .dialog()
        .file()
        .set_title("Select your Steam installation folder (the one containing steam.exe)")
        .set_directory(&start_dir)
        .blocking_pick_folder();

    let selected = match picked {
        // Persist the canonical form immediately at the source: the frontend
        // saves this value verbatim, and normalization is idempotent.
        Some(file_path) => file_path_to_string(file_path)?.map(|path| normalize_steam_path(&path)),
        None => None,
    };
    if let Some(path) = &selected {
        crate::desk_log_info!("steam", "Steam folder picked: '{}'", path);
    }
    Ok(selected.filter(|path| !path.is_empty()))
}

fn pick_steam_folder_start_dir(app: &tauri::AppHandle) -> PathBuf {
    let configured = load_settings(app).steam_path;
    let normalized = normalize_steam_path(&configured);
    if !normalized.is_empty() {
        let dir = PathBuf::from(&normalized);
        // Accept the configured path itself, or its parent when the stored
        // value points at a file / no longer exists (dialog still opens near
        // the user's intent instead of a generic location).
        if dir.is_dir() {
            return dir;
        }
        if let Some(parent) = dir.parent().filter(|parent| parent.is_dir()) {
            return parent.to_path_buf();
        }
    }
    if let Some(detected) = crate::steam::resolve::detect_steam_path() {
        return detected;
    }
    PathBuf::from(crate::steam::resolve::LEGACY_DEFAULT_STEAM_PATH)
}

/// Live validation result for the Settings UI: never fails, always answers.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamPathCheck {
    pub valid: bool,
    pub normalized: String,
    pub error: Option<String>,
}

/// Validate an arbitrary Steam path string for live UI feedback.
/// Read-only: inspects the filesystem, writes nothing.
#[tauri::command]
pub fn check_steam_path(path: String) -> SteamPathCheck {
    match resolve_steam_path(&path) {
        Ok(resolved) => SteamPathCheck {
            valid: true,
            normalized: resolved.display().to_string(),
            error: None,
        },
        Err(error) => SteamPathCheck {
            valid: false,
            normalized: normalize_steam_path(&path),
            error: Some(error.message(&path)),
        },
    }
}

/// Best-effort Steam auto-detection (registry → running process →
/// well-known locations). Returns `None` when nothing is found.
#[tauri::command]
pub fn detect_steam_path() -> Option<String> {
    let found = crate::steam::resolve::detect_steam_installation();
    match &found {
        Some((path, source)) => crate::desk_log_info!(
            "steam",
            "Auto-detected Steam at {} (source={})",
            path.display(),
            source.as_log_label()
        ),
        None => crate::desk_log_warn!("steam", "Steam auto-detection found nothing"),
    }
    found.map(|(path, _)| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn repair_appinfo_moves_v30_sharded_directory() {
        let dir = tempdir().expect("tempdir");
        let appinfo_dir = dir.path().join("appcache").join("appinfo");
        std::fs::create_dir_all(&appinfo_dir).expect("appinfo dir");
        std::fs::write(appinfo_dir.join("appinfo_00.vdf"), vec![0u8; 100]).expect("b0");
        std::fs::write(appinfo_dir.join("appinfo_b8.vdf"), vec![0u8; 250]).expect("b8");

        let res = repair_appinfo_cache_in_dir(dir.path(), "20261217-164500").expect("repair v30");
        assert!(!appinfo_dir.exists());
        let backup = dir
            .path()
            .join("appcache")
            .join("appinfo.bak-20261217-164500");
        assert!(backup.is_dir());
        assert_eq!(res.backup_path, backup.to_string_lossy());
        assert_eq!(res.bytes, 350);
    }

    #[test]
    fn repair_appinfo_moves_v29_monolithic_file() {
        let dir = tempdir().expect("tempdir");
        let appcache = dir.path().join("appcache");
        std::fs::create_dir_all(&appcache).expect("appcache");
        let file = appcache.join("appinfo.vdf");
        std::fs::write(&file, vec![0u8; 128]).expect("v29");

        let res = repair_appinfo_cache_in_dir(dir.path(), "20261217-164500").expect("repair v29");
        assert!(!file.exists());
        let backup = appcache.join("appinfo.vdf.bak-20261217-164500");
        assert!(backup.is_file());
        assert_eq!(res.backup_path, backup.to_string_lossy());
        assert_eq!(res.bytes, 128);
    }

    #[test]
    fn repair_appinfo_moves_both_v30_dir_and_stale_v29_file() {
        let dir = tempdir().expect("tempdir");
        let appcache = dir.path().join("appcache");
        let appinfo_dir = appcache.join("appinfo");
        std::fs::create_dir_all(&appinfo_dir).expect("appinfo dir");
        std::fs::write(appinfo_dir.join("appinfo_00.vdf"), vec![0u8; 200]).expect("v30");
        let v29_file = appcache.join("appinfo.vdf");
        std::fs::write(&v29_file, vec![0u8; 50]).expect("v29");

        let res = repair_appinfo_cache_in_dir(dir.path(), "20261217-164500").expect("repair both");
        assert!(!appinfo_dir.exists());
        assert!(!v29_file.exists());
        assert!(appcache.join("appinfo.bak-20261217-164500").is_dir());
        assert!(appcache.join("appinfo.vdf.bak-20261217-164500").is_file());
        assert_eq!(res.bytes, 250);
    }

    #[test]
    fn repair_appinfo_errors_when_cache_missing() {
        let dir = tempdir().expect("tempdir");
        let err = repair_appinfo_cache_in_dir(dir.path(), "20261217-164500")
            .err()
            .expect("should fail");
        assert!(err.contains("appinfo"));
    }

    #[test]
    fn ensure_no_active_update_blocks_while_steam_sync_in_progress() {
        let _guard = crate::steam::downgrade::DowngradeGuard::try_acquire().expect("acquire guard");
        let err = ensure_no_active_update("restart_steam")
            .expect_err("should block while Steam sync is running");
        assert!(err.contains("Steam"));
    }
}
