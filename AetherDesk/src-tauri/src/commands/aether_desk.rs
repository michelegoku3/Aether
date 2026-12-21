//! Tauri commands for AetherDesk self-management (update / uninstall).
//!
//! These commands are thin wrappers: all update logic lives in
//! [`crate::updater::desk`], keeping this file decoupled and easy to maintain.

use crate::core::settings::{load_settings, SettingsManager};
use crate::updater::desk;
use crate::updater::github::{GithubReleaseManager, TestChannel};
use tauri::Emitter;

/// Event name of the desk update progress stream; mirrors
/// `DESK_UPDATE_PROGRESS_EVENT` in `src/constants/updates.ts`.
pub const DESK_UPDATE_PROGRESS_EVENT: &str = "desk-update://progress";

/// Bytes that may pass between two download events. A network chunk is 16-64 KB
/// and every event crosses the IPC boundary, so only 200 KB steps and the last
/// chunk are reported.
pub(crate) const PROGRESS_STEP_BYTES: u64 = 200 * 1024;

/// Whether a tick is worth an IPC event: phase changes always are, and so are
/// download ticks once 200 KB passed or the body is complete.
pub(crate) fn should_report(
    phase: desk::UpdatePhase,
    received: u64,
    total: Option<u64>,
    last_reported: u64,
) -> bool {
    let is_download_tick = phase == desk::UpdatePhase::Downloading && received > 0;
    let reached_total = total.is_some_and(|total| received >= total);
    !is_download_tick
        || reached_total
        || received.saturating_sub(last_reported) >= PROGRESS_STEP_BYTES
}

/// Payload of `desk-update://progress`; camelCase per `docs/shared_contracts.md` §7.
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProgressPayload {
    phase: &'static str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
}

/// Pushes the update phases to the AETHER panel.
///
/// A closed window is not an error: the update keeps running headless and the
/// next launch shows the result.
struct UpdateProgressEmitter {
    app: tauri::AppHandle,
    last_reported_bytes: u64,
}

impl UpdateProgressEmitter {
    fn new(app: tauri::AppHandle) -> Self {
        Self {
            app,
            last_reported_bytes: 0,
        }
    }

    fn emit(&mut self, phase: desk::UpdatePhase, received: u64, total: Option<u64>) {
        if !should_report(phase, received, total, self.last_reported_bytes) {
            return;
        }
        self.last_reported_bytes = received;
        let _ = self.app.emit(
            DESK_UPDATE_PROGRESS_EVENT,
            UpdateProgressPayload {
                phase: phase.wire_name(),
                downloaded_bytes: received,
                total_bytes: total,
            },
        );
    }
}

/// Reports whether AetherDesk is running inside its own folder or directly
/// inside a protected user directory / drive root.
#[tauri::command]
pub fn get_install_location_status(
) -> Result<crate::updater::desk_uninstall::InstallLocationStatus, String> {
    let status = crate::updater::desk_uninstall::check_install_location();
    if status.valid {
        crate::desk_log_info!(
            "lifecycle",
            "Install location validated: {}",
            status.install_root
        );
    } else {
        crate::desk_log_warn!(
            "lifecycle",
            "Install location blocked: {} is protected folder ({})",
            status.install_root,
            status.protected_folder.as_deref().unwrap_or("unknown")
        );
    }
    Ok(status)
}

/// Creates (or updates) a Desktop `.lnk` shortcut pointing to the running
/// `AetherDesk.exe`. Runs on a blocking worker so PowerShell never stalls the
/// async runtime.
#[tauri::command]
pub async fn create_desktop_shortcut() -> Result<String, String> {
    tokio::task::spawn_blocking(crate::core::shell_shortcuts::create_desktop_shortcut)
        .await
        .map_err(|e| format!("Shortcut task failed: {e}"))?
}

/// Instant, local-only report of the running AetherDesk version. Unlike
/// `check_aether_desk_update` it performs no network call, so the UI can show
/// the correct version from the first render instead of a placeholder.
#[tauri::command]
pub fn get_desk_version(app: tauri::AppHandle) -> Result<String, String> {
    Ok(app.package_info().version.to_string())
}

/// Returns `true` when AetherDesk is currently running with an elevated
/// (Administrator) Windows token.
#[tauri::command]
pub fn is_running_elevated() -> Result<bool, String> {
    Ok(crate::core::elevation::is_elevated())
}

/// Relaunches AetherDesk with administrator privileges via UAC (`runas`).
///
/// The new elevated instance receives `--wait-pid <current_pid>` so it waits
/// for this unelevated process to release the single-instance lock before
/// opening its window. If the user declines the UAC prompt, the current
/// unelevated instance stays open and an error is returned.
#[tauri::command]
pub fn relaunch_as_admin(app: tauri::AppHandle) -> Result<(), String> {
    if crate::core::elevation::is_elevated() {
        return Ok(());
    }
    let exe = std::env::current_exe()
        .map_err(|error| format!("Failed to locate AetherDesk executable: {error}"))?;
    let pid = std::process::id();
    crate::desk_log_info!(
        "lifecycle",
        "Requesting elevated relaunch of {} (parent pid={})",
        exe.display(),
        pid
    );
    match crate::core::elevation::spawn_elevated_relaunch(&exe, pid) {
        Ok(()) => {
            app.exit(0);
            Ok(())
        }
        Err(crate::core::elevation::ElevationError::Cancelled) => {
            crate::desk_log_info!("lifecycle", "Elevated relaunch cancelled by user");
            Err("Administrator elevation was cancelled.".to_string())
        }
        Err(error) => {
            crate::desk_log_error!("lifecycle", "Elevated relaunch failed: {}", error);
            Err(format!("Failed to restart as Administrator: {error}"))
        }
    }
}

/// Result of probing the `tdesk-*` test channel.
///
/// `Some(info)` = a test build is published and it is the answer; `None` = fall
/// through to the stable `desk-*` channel (nothing published, channel known
/// empty in this session, or a lookup failure that is not the user's problem).
async fn test_channel_desk_update_info(
    current_version: String,
    origin: &str,
) -> Option<crate::updater::github::ComponentUpdateInfo> {
    // Same session-level memo as the DLL check: an unpublished test channel is
    // not worth two API requests on every startup.
    if crate::updater::github::test_channel_recently_empty(TestChannel::Desk) {
        crate::desk_log_info!(
            "updater",
            "tdesk-* channel known empty (checked recently): using the stable desk-* channel"
        );
        return None;
    }

    let manager = GithubReleaseManager::new();
    crate::desk_log_info!("updater", "Test updates enabled: probing tdesk-* first");
    match manager.fetch_latest_desk_test_release(origin).await {
        Ok(release) => {
            let info = GithubReleaseManager::build_desk_test_update_info(current_version, &release);
            crate::desk_log_info!(
                "updater",
                "AetherDesk TEST check: installed={} latest={} tag={} update_available={}",
                info.installed_version,
                info.latest_version,
                info.latest_tag,
                info.update_available
            );
            Some(info)
        }
        Err(error) if crate::updater::github::channel_has_no_release(&error) => {
            crate::desk_log_info!(
                "updater",
                "No tdesk-* release published ({}). Using the stable desk-* channel.",
                error
            );
            None
        }
        Err(error) => {
            crate::desk_log_warn!(
                "updater",
                "No usable tdesk-* release ({}). Falling through to stable desk-*",
                error
            );
            None
        }
    }
}

/// Reports the installed version and whether an update is available.
///
/// When testing releases are enabled, a `tdesk-*` release takes priority **only
/// if its version is newer** than the installed one. Otherwise it falls back to
/// the latest stable `desk-*` release (version-gated). `is_test` tells the UI
/// how to color the update dot.
#[tauri::command]
pub async fn check_aether_desk_update(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let current_version = app.package_info().version.to_string();
    crate::desk_log_info!(
        "updater",
        "Checking for AetherDesk updates (installed={})",
        current_version
    );
    let manager = GithubReleaseManager::new();

    // Origin label: this same check is reachable from the startup pass, the
    // DLL/Desk-change path and the manual Check button, so the log line
    // identifies which one ran.
    let origin = "desk-check";
    if load_settings(&app).enable_test_updates {
        if let Some(info) = test_channel_desk_update_info(current_version.clone(), origin).await {
            return serde_json::to_value(info)
                .map_err(|e| format!("Failed to serialize desk test update info: {e}"));
        }
    }

    let release = match manager.fetch_latest_desk_release(origin).await {
        Ok(release) => release,
        Err(error) => {
            crate::desk_log_error!("updater", "AetherDesk update check failed: {}", error);
            return Err(error);
        }
    };

    let info = GithubReleaseManager::build_desk_update_info(current_version, &release);
    crate::desk_log_info!(
        "updater",
        "AetherDesk check: installed={} latest={} tag={} update_available={}",
        info.installed_version,
        info.latest_version,
        info.latest_tag,
        info.update_available
    );
    serde_json::to_value(info).map_err(|e| format!("Failed to serialize desk update info: {e}"))
}

/// Downloads the latest portable ZIP, stages it, and schedules a restart to
/// apply it. The running instance exits so the swap can take place.
#[tauri::command]
pub async fn install_aether_desk_update(app: tauri::AppHandle) -> Result<String, String> {
    // One update at a time: a second click before the UI disables the button
    // would write the same temp ZIP from two downloads. The slot is released
    // when it goes out of scope, on every return path.
    let Some(_slot) = desk::claim_update_slot() else {
        crate::desk_log_warn!(
            "updater",
            "AetherDesk update refused: another update is already running"
        );
        return Err("AetherDesk update is already running".to_string());
    };

    let location = crate::updater::desk_uninstall::check_install_location();
    if !location.valid {
        crate::desk_log_warn!(
            "updater",
            "Refusing update before download: install root {} is protected folder ({})",
            location.install_root,
            location
                .protected_folder
                .as_deref()
                .unwrap_or("protected folder")
        );
        return Err(crate::updater::desk_uninstall::protected_install_error_message(&location));
    }

    crate::desk_log_info!(
        "updater",
        "Starting download and installation of AetherDesk portable update..."
    );
    let mut emitter = UpdateProgressEmitter::new(app.clone());
    let prepared = match desk::prepare_update(&app, &mut |phase, received, total| {
        emitter.emit(phase, received, total);
    })
    .await
    {
        Ok(Some(prepared)) => prepared,
        Ok(None) => {
            crate::desk_log_info!(
                "updater",
                "AetherDesk portable update check: already up to date"
            );
            return Ok("AetherDesk is already up to date.".to_string());
        }
        Err(error) => return Err(error),
    };

    crate::desk_log_info!(
        "updater",
        "AetherDesk update staged at {}; scheduling restart and exiting current instance",
        prepared.app_root.display()
    );
    emitter.emit(desk::UpdatePhase::Staging, 0, None);
    desk::schedule_restart(&prepared)?;

    emitter.emit(desk::UpdatePhase::Restarting, 0, None);

    // Exit so the original exe is unlocked and the staged updater can swap files.
    app.exit(0);
    Ok("AetherDesk update downloaded. Restarting to apply...".to_string())
}

/// Restores AetherDesk to the stable build (leaves the test channel): downloads
/// the latest `desk-*` release, stages it and restarts the app to apply it.
/// Also switches `enable_test_updates` off in settings: after the restore the
/// app runs a stable build (which may even be older than the current UI), so
/// the switch and button stay consistent (switch OFF → Uninstall button).
#[tauri::command]
pub async fn restore_stable_desk(app: tauri::AppHandle) -> Result<String, String> {
    // Restore downloads into the same workdir as the update: without the slot,
    // two runs would truncate each other's ZIP and staging tree.
    let Some(_slot) = desk::claim_update_slot() else {
        crate::desk_log_warn!(
            "updater",
            "Stable restore refused: another update is already running"
        );
        return Err("AetherDesk update is already running".to_string());
    };

    let location = crate::updater::desk_uninstall::check_install_location();
    if !location.valid {
        crate::desk_log_warn!(
            "updater",
            "Refusing update before download: install root {} is protected folder ({})",
            location.install_root,
            location
                .protected_folder
                .as_deref()
                .unwrap_or("protected folder")
        );
        return Err(crate::updater::desk_uninstall::protected_install_error_message(&location));
    }

    crate::desk_log_info!(
        "updater",
        "Restoring stable AetherDesk build (leaving test channel)..."
    );
    let mut emitter = UpdateProgressEmitter::new(app.clone());
    let prepared = desk::prepare_stable_restore(&mut |phase, received, total| {
        emitter.emit(phase, received, total);
    })
    .await?;
    let Some(prepared) = prepared else {
        return Ok("AetherDesk is already on the latest stable build.".to_string());
    };

    // Turn the test-updates switch off so the UI is consistent after restart.
    {
        let manager = SettingsManager::new(&app);
        manager.update("restore-stable", |settings| {
            settings.enable_test_updates = false;
            Ok(())
        })?;
        crate::desk_log_info!(
            "updater",
            "Disabled test updates while restoring stable build"
        );
    }

    crate::desk_log_info!(
        "updater",
        "Stable AetherDesk staged at {}; scheduling restart and exiting current instance",
        prepared.app_root.display()
    );
    emitter.emit(desk::UpdatePhase::Staging, 0, None);
    desk::schedule_restart(&prepared)?;
    emitter.emit(desk::UpdatePhase::Restarting, 0, None);

    app.exit(0);
    Ok("Stable AetherDesk restored. Restarting to apply...".to_string())
}

/// Portable uninstall:
/// 1. stages an external helper (`aether_uninstaller.exe` in system temp);
/// 2. the helper removes only verified application files and, when requested,
///    the AetherData subtree; unrelated files and kept data remain in place;
/// 3. this process hard-exits so WebView2 cannot keep it alive in background.
///
/// Steam cleanup (Reset Path) is orchestrated by the frontend *before* this
/// command when the user confirmed it in the steam-clean modal.
///
/// `delete_user_data`:
/// - `true`  → also remove AetherData
/// - `false` → keep AetherData in its current directory
#[tauri::command]
pub fn uninstall_aether_desk(_app: tauri::AppHandle, delete_user_data: bool) -> Result<(), String> {
    crate::desk_log_info!(
        "lifecycle",
        "AetherDesk uninstall requested (delete_user_data={})",
        delete_user_data
    );
    desk::schedule_uninstall(delete_user_data)?;
    // Hard exit: `app.exit` alone can leave WebView2 / the process alive long
    // enough that the install folder stays locked (empty folder leftover).
    std::process::exit(0);
}
