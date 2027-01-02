use super::{command_steam_path, configured_steam_path};
use crate::core::settings::load_settings;
use crate::steam::resolve::resolve_steam_path;
use crate::updater::dll::DllInstaller;
use crate::updater::dll_version::read_installed_dll_version;
use crate::updater::github::{self, GithubReleaseManager, TestChannel};
use tauri::Emitter;

use crate::core::op_gate::{self, GlobalOp, GlobalOpGuard};

/// Event name of the AetherDLL install/update progress stream; mirrors
/// `DLL_UPDATE_PROGRESS_EVENT` in `src/constants/updates.ts`.
pub const DLL_UPDATE_PROGRESS_EVENT: &str = "dll-update://progress";

/// Minimum byte delta between consecutive download progress events.
pub(crate) const DLL_PROGRESS_STEP_BYTES: u64 = 128 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DllUpdatePhase {
    LookingUp,
    Downloading,
    Verifying,
    Installing,
}

impl DllUpdatePhase {
    pub(crate) fn wire_name(self) -> &'static str {
        match self {
            Self::LookingUp => "looking-up",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Installing => "installing",
        }
    }
}

pub(crate) fn should_report_dll_progress(
    phase: DllUpdatePhase,
    received: u64,
    total: Option<u64>,
    last_reported: u64,
) -> bool {
    let is_download_tick = phase == DllUpdatePhase::Downloading && received > 0;
    let reached_total = total.is_some_and(|total| received >= total);
    !is_download_tick
        || reached_total
        || received.saturating_sub(last_reported) >= DLL_PROGRESS_STEP_BYTES
}

/// Payload of `dll-update://progress`; camelCase per `docs/shared_contracts.md` §7.
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DllUpdateProgressPayload {
    phase: &'static str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
}

struct DllProgressEmitter {
    app: tauri::AppHandle,
    last_reported_bytes: u64,
}

impl DllProgressEmitter {
    fn new(app: tauri::AppHandle) -> Self {
        Self {
            app,
            last_reported_bytes: 0,
        }
    }

    fn emit(&mut self, phase: DllUpdatePhase, received: u64, total: Option<u64>) {
        if !should_report_dll_progress(phase, received, total, self.last_reported_bytes) {
            return;
        }
        self.last_reported_bytes = received;
        let _ = self.app.emit(
            DLL_UPDATE_PROGRESS_EVENT,
            DllUpdateProgressPayload {
                phase: phase.wire_name(),
                downloaded_bytes: received,
                total_bytes: total,
            },
        );
    }
}

fn acquire_dll_op(op_name: &'static str) -> Result<GlobalOpGuard<'static>, String> {
    op_gate::try_acquire(GlobalOp::DllOp, op_name)
}

#[tauri::command]
pub fn get_installed_dll_version(app: tauri::AppHandle) -> String {
    // Path from settings, not from the client. When missing or Steam is not
    // reachable the answer stays "N/A": the DLL panel must be able to say
    // "not installed" without it becoming a user-facing error.
    let steam_path = configured_steam_path(&app).unwrap_or_default();
    if resolve_steam_path(&steam_path).is_err() {
        return "N/A".to_string();
    }
    let raw = read_installed_dll_version(std::path::Path::new(&steam_path))
        .unwrap_or_else(|| "N/A".to_string());
    GithubReleaseManager::display_version_from_tag(&raw)
}

#[tauri::command]
pub async fn check_aether_dll_update(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let steam_path = configured_steam_path(&app).unwrap_or_default();
    // An unreachable Steam root means "unknown", never "update available":
    // without this, installed="N/A" compares as older than any tag and shows
    // a spurious update badge (plus pointless GitHub calls).
    if resolve_steam_path(&steam_path).is_err() {
        return Ok(serde_json::json!({
            "installed_version": "N/A",
            "latest_version": "N/A",
            "update_available": false,
            "is_test": false
        }));
    }

    // The only supported installation has three coherent PE version resources.
    let is_installed = DllInstaller::new(&steam_path).verify_installation();
    let installed_version = read_installed_dll_version(std::path::Path::new(&steam_path))
        .unwrap_or_else(|| "N/A".to_string());

    // Origin label: the update check is reachable from the startup pass, the
    // DLL-change path and the manual Check button, so the log line identifies
    // which one ran.
    let origin = "dll-check";
    // Testing releases (`tdll-*`) take priority when enabled. Their version is
    // gated by `dll_update_available`, exactly like stable releases: if the test
    // release is not newer than installed, `update_available` is false and no dot
    // is shown, without falling through to the stable stream.
    crate::desk_log_info!(
        "updater",
        "Checking for AetherDLL updates (installed={}, is_installed={}, steam_path='{}')",
        installed_version,
        is_installed,
        steam_path
    );

    if load_settings(&app).enable_test_updates {
        if let Some(response) =
            test_channel_update_response(is_installed, &installed_version, origin).await
        {
            return Ok(response);
        }
    }

    let manager = GithubReleaseManager::new();
    let (latest_tag, download_url) = match manager.fetch_latest_dll_release("dll-install").await {
        Ok(pair) => pair,
        Err(error) => {
            crate::desk_log_error!("updater", "AetherDLL update check failed: {}", error);
            return Err(error);
        }
    };
    let latest_version = GithubReleaseManager::component_version_from_tag(&latest_tag);
    let update_available = dll_update_available(is_installed, &installed_version, &latest_tag);
    crate::desk_log_info!(
        "updater",
        "AetherDLL check: installed={} is_installed={} latest={} tag={} url={} update_available={}",
        installed_version,
        is_installed,
        latest_version,
        latest_tag,
        download_url,
        update_available
    );

    Ok(serde_json::json!({
        "installed_version": GithubReleaseManager::display_version_from_tag(&installed_version),
        "latest_version": GithubReleaseManager::display_version_from_tag(&latest_version),
        "latest_tag": latest_tag,
        "update_available": update_available,
        "is_test": false
    }))
}

/// Result of probing the `tdll-*` test channel during an update check.
///
/// `Some(response)` means the test channel published a release and the check is
/// finished. `None` means "fall through to the stable `dll-*` channel", which
/// covers all three legitimate reasons: the test channel published nothing, it
/// is known to be empty in this session, or its lookup failed for a reason that
/// is not the user's problem to solve.
async fn test_channel_update_response(
    is_installed: bool,
    installed_version: &str,
    origin: &str,
) -> Option<serde_json::Value> {
    // A session-level memo skips a probe that cannot answer yet: without it,
    // every check on an install with no test build published would spend two
    // GitHub API requests to learn the same "not published". A published
    // release clears the memo immediately, so this never delays a real test
    // build.
    if github::test_channel_recently_empty(TestChannel::Dll) {
        crate::desk_log_info!(
            "updater",
            "tdll-* channel known empty (checked recently): using the stable dll-* channel"
        );
        return None;
    }

    crate::desk_log_info!("updater", "Test updates enabled: probing tdll-* first");
    match GithubReleaseManager::new()
        .fetch_latest_dll_test_release(origin)
        .await
    {
        Ok((tag, url)) => {
            let latest_version = GithubReleaseManager::component_version_from_tag(&tag);
            let update_available = dll_update_available(is_installed, installed_version, &tag);
            crate::desk_log_info!(
                "updater",
                "AetherDLL TEST check: installed={} is_installed={} latest={} tag={} url={} update_available={}",
                installed_version,
                is_installed,
                latest_version,
                tag,
                url,
                update_available
            );
            Some(serde_json::json!({
                "installed_version": GithubReleaseManager::display_version_from_tag(installed_version),
                "latest_version": GithubReleaseManager::display_version_from_tag(&latest_version),
                "latest_tag": tag,
                "update_available": update_available,
                "is_test": true
            }))
        }
        Err(error) if github::channel_has_no_release(&error) => {
            // Expected whenever no test build is published: not a fault.
            crate::desk_log_info!(
                "updater",
                "No tdll-* release published ({}). Using the stable dll-* channel.",
                error
            );
            None
        }
        Err(error) => {
            crate::desk_log_warn!(
                "updater",
                "No usable tdll-* release ({}). Falling through to stable dll-*",
                error
            );
            None
        }
    }
}

#[tauri::command]
pub async fn install_aether_dll(
    app: tauri::AppHandle,
    origin: Option<String>,
    allow_steam_kill: bool,
) -> Result<String, String> {
    let _dll_guard = acquire_dll_op("install_aether_dll")?;
    let origin = origin.unwrap_or_else(|| "dll-install".to_string());
    // Strict validation first: fail fast before any download or Steam-side write.
    // The path comes from settings and is already validated in here.
    let steam_path = command_steam_path(&app)?;
    crate::desk_log_info!(
        "updater",
        "AetherDLL install requested (origin={}, steam_path='{}')",
        origin,
        steam_path
    );

    // File-system + process work: keep it off the async runtime so the
    // Windows wait for Steam to exit never blocks a tokio worker.
    let check_root = steam_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        ensure_steam_closed(std::path::Path::new(&check_root), allow_steam_kill)
    })
    .await
    .map_err(|error| format!("Steam check failed to run: {error}"))??;
    crate::desk_log_info!(
        "updater",
        "Starting installation of AetherDLL into steam_path='{}'",
        steam_path
    );

    let mut progress = DllProgressEmitter::new(app.clone());
    progress.emit(DllUpdatePhase::LookingUp, 0, None);

    let installed_version =
        crate::updater::dll_version::read_installed_dll_version(std::path::Path::new(&steam_path));
    let manager = GithubReleaseManager::new();

    // Testing releases take priority when enabled, but never silently downgrade
    // a newer already-installed DLL or a newer stable release.
    let (tag_name, asset) = if load_settings(&app).enable_test_updates {
        let test_candidate = match manager
            .fetch_latest_dll_test_release_asset("dll-install")
            .await
        {
            Ok(pair) => Some(pair),
            Err(error) if crate::updater::github::channel_has_no_release(&error) => {
                crate::desk_log_info!(
                    "updater",
                    "No tdll-* release published ({}). Installing from the stable dll-* channel.",
                    error
                );
                None
            }
            Err(error) => {
                crate::desk_log_warn!(
                    "updater",
                    "TEST DLL release unavailable ({}). Using stable dll-*",
                    error
                );
                None
            }
        };
        if let Some((test_tag, test_asset)) = test_candidate {
            let test_is_older_than_installed = installed_version
                .as_deref()
                .is_some_and(|inst| !GithubReleaseManager::latest_is_newer_than(inst, &test_tag));
            if test_is_older_than_installed {
                crate::desk_log_warn!(
                    "updater",
                    "sm=dll_updater event=test_downgrade_blocked installed={} test_tag={} action=fallback_stable",
                    installed_version.as_deref().unwrap_or("none"),
                    test_tag
                );
                let (stable_tag, stable_asset) = manager
                    .fetch_latest_dll_release_asset("dll-install")
                    .await?;
                select_dll_install_release(
                    installed_version.as_deref(),
                    Some((test_tag, test_asset)),
                    (stable_tag, stable_asset),
                )
            } else {
                crate::desk_log_info!("updater", "Install will use TEST DLL tag {}", test_tag);
                (test_tag, test_asset)
            }
        } else {
            manager
                .fetch_latest_dll_release_asset("dll-install")
                .await?
        }
    } else {
        manager
            .fetch_latest_dll_release_asset("dll-install")
            .await?
    };
    let download_url = asset.browser_download_url.clone();

    crate::desk_log_info!(
        "updater",
        "Downloading AetherDLL release tag {} from {}",
        tag_name,
        download_url
    );

    let mut response = reqwest::Client::new()
        .get(&download_url)
        .header("User-Agent", "AetherDesk-Downloader")
        .send()
        .await
        .map_err(|e| {
            crate::desk_log_error!("updater", "AetherDLL download network error: {}", e);
            "Could not reach the download server. Check your internet connection and try again."
                .to_string()
        })?;

    crate::desk_log_info!("updater", "AetherDLL download HTTP {}", response.status());
    if !response.status().is_success() {
        crate::desk_log_error!(
            "updater",
            "AetherDLL download failed: HTTP {} from {}",
            response.status(),
            download_url
        );
        return Err(format!(
            "Download server returned HTTP {}.",
            response.status()
        ));
    }

    let total_bytes = response.content_length();
    progress.emit(DllUpdatePhase::Downloading, 0, total_bytes);

    let temp_zip_path = std::env::temp_dir().join("aether_dll_latest.zip");
    {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&temp_zip_path).await.map_err(|e| {
            crate::desk_log_error!("updater", "AetherDLL temp zip create error: {}", e);
            "Could not save the temporary download file.".to_string()
        })?;
        let mut received: u64 = 0;
        loop {
            let chunk = match response.chunk().await {
                Ok(chunk) => chunk,
                Err(e) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&temp_zip_path).await;
                    crate::desk_log_error!("updater", "AetherDLL download body error: {}", e);
                    return Err(
                        "Could not read the downloaded update. Please try again.".to_string()
                    );
                }
            };
            let Some(chunk) = chunk else { break };
            if let Err(e) = file.write_all(&chunk).await {
                drop(file);
                let _ = tokio::fs::remove_file(&temp_zip_path).await;
                crate::desk_log_error!("updater", "AetherDLL temp zip write error: {}", e);
                return Err("Could not save the temporary download file.".to_string());
            }
            received = received.saturating_add(chunk.len() as u64);
            progress.emit(DllUpdatePhase::Downloading, received, total_bytes);
        }
        if let Err(e) = file.sync_all().await {
            drop(file);
            let _ = tokio::fs::remove_file(&temp_zip_path).await;
            crate::desk_log_error!("updater", "AetherDLL temp zip flush error: {}", e);
            return Err("Could not save the temporary download file.".to_string());
        }
        crate::desk_log_info!("updater", "AetherDLL zip size={} bytes", received);
    }

    progress.emit(DllUpdatePhase::Verifying, 0, None);
    if let Err(error) = crate::updater::github::verify_file_sha256(
        &temp_zip_path,
        asset.digest.as_deref(),
        &format!("AetherDLL {tag_name}"),
    ) {
        let _ = std::fs::remove_file(&temp_zip_path);
        return Err(error);
    }

    let installer = DllInstaller::new(&steam_path);
    // The download can take a while: Steam may have been reopened since the
    // consent. Refuse with the readable message instead of surfacing a raw
    // file-lock error; never kill here, the consent was for the Steam that was
    // open before the download.
    if let Err(error) = ensure_steam_closed(std::path::Path::new(&steam_path), false) {
        let _ = std::fs::remove_file(&temp_zip_path);
        return Err(error);
    }
    progress.emit(DllUpdatePhase::Installing, 0, None);
    let install_result = installer.install_from_zip_for_tag(&temp_zip_path, Some(&tag_name));
    let _ = std::fs::remove_file(temp_zip_path);

    match install_result {
        Ok(()) => {
            crate::desk_log_info!(
                "updater",
                "AetherDLL {} successfully installed into Steam directory '{}'",
                tag_name,
                steam_path
            );
            Ok(format!("AetherDLL {} installed into Steam.", tag_name))
        }
        Err(error) => {
            crate::desk_log_error!(
                "updater",
                "AetherDLL {} install failed in '{}': {}",
                tag_name,
                steam_path,
                error
            );
            Err(error)
        }
    }
}

#[tauri::command]
pub async fn uninstall_aether_dll(
    app: tauri::AppHandle,
    allow_steam_kill: bool,
) -> Result<String, String> {
    let _dll_guard = acquire_dll_op("uninstall_aether_dll")?;
    let steam_path = command_steam_path(&app)?;

    // Killing Steam and replacing files in its folder is blocking work: keep
    // it off the async runtime so the window never freezes.
    tauri::async_runtime::spawn_blocking(move || {
        ensure_steam_closed(std::path::Path::new(&steam_path), allow_steam_kill)?;
        crate::desk_log_info!(
            "updater",
            "Uninstalling AetherDLL from Steam directory '{}'",
            steam_path
        );

        DllInstaller::new(&steam_path).uninstall()?;
        Ok("AetherDLL files removed from Steam.".to_string())
    })
    .await
    .map_err(|error| {
        crate::desk_log_error!("updater", "Uninstall task failed: {error}");
        "Uninstall failed unexpectedly. Check logs for details.".to_string()
    })?
}

#[tauri::command]
pub async fn reset_aether_steam_path(
    app: tauri::AppHandle,
    allow_steam_kill: bool,
) -> Result<String, String> {
    super::steam::ensure_no_active_update("reset_aether_steam_path")?;
    let steam_path = command_steam_path(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        ensure_steam_closed(std::path::Path::new(&steam_path), allow_steam_kill)?;
        crate::desk_log_info!(
            "updater",
            "Resetting Aether files in Steam directory '{}'",
            steam_path
        );

        let removed = DllInstaller::new(&steam_path).reset_aether_files()?;
        crate::desk_log_info!(
            "updater",
            "Steam path reset completed: removed {} item(s) from '{}'",
            removed,
            steam_path
        );
        Ok(format!(
            "Steam reset complete: removed {} Aether item(s).",
            removed
        ))
    })
    .await
    .map_err(|error| {
        crate::desk_log_error!("updater", "Reset task failed: {error}");
        "Reset failed unexpectedly. Check logs for details.".to_string()
    })?
}

/// Reports residual Aether artifacts, including the obsolete Steam proxy.
/// Reset Path removes the proxy as part of normal Aether cleanup.
/// Safe while Steam is running — read-only probe for the Uninstall confirm UI.
#[tauri::command]
pub fn probe_aether_steam_residuals(app: tauri::AppHandle) -> Result<usize, String> {
    let steam_path = configured_steam_path(&app).unwrap_or_default();
    if resolve_steam_path(&steam_path).is_err() {
        return Ok(0);
    }
    let count = DllInstaller::new(&steam_path).count_aether_residuals();
    crate::desk_log_info!(
        "lifecycle",
        "Probed Aether Steam residuals: {} item(s)",
        count
    );
    Ok(count)
}

const STEAM_RUNNING_ERROR: &str =
    "Steam is currently running. Close Steam completely before installing, uninstalling, or resetting AetherDLL files.";

/// Steam must not hold the DLLs while we replace them. `allow_steam_kill` is
/// the user's YES from the close popup: without it the command refuses even
/// when Steam is open, so a stale or hostile client cannot make AetherDesk
/// terminate anything silently. `steam_root` locates the game folders; it is
/// read only when that consent exists.
fn ensure_steam_closed(steam_root: &std::path::Path, allow_steam_kill: bool) -> Result<(), String> {
    crate::core::steam_process::ensure_steam_closed_with_message(
        steam_root,
        allow_steam_kill,
        STEAM_RUNNING_ERROR,
        "an AetherDLL operation",
    )
}

/// Selects the DLL release to install when test updates are enabled.
/// Prevents silently downgrading a newer installed or stable release to an
/// older `tdll-*` tag.
fn select_dll_install_release<T>(
    installed: Option<&str>,
    test_release: Option<(String, T)>,
    stable_release: (String, T),
) -> (String, T) {
    let Some((test_tag, test_val)) = test_release else {
        return stable_release;
    };
    let stable_tag = &stable_release.0;
    let test_newer_than_stable = GithubReleaseManager::latest_is_newer_than(stable_tag, &test_tag);
    let test_newer_than_installed = installed
        .map(|inst| GithubReleaseManager::latest_is_newer_than(inst, &test_tag))
        .unwrap_or(true);
    if test_newer_than_stable && test_newer_than_installed {
        (test_tag, test_val)
    } else {
        stable_release
    }
}

/// Whether the AetherDLL panel should offer an update for `latest_tag`.
///
/// When all 3 DLL files are present on disk but their version is `N/A`
/// (legacy pre-resource build, mismatched binaries, or unreadable PE version),
/// offering an update lets the user repair/upgrade in one click instead of
/// leaving the button disabled as "Updated". When the DLL is not installed,
/// updates stay false so the button shows "Install".
pub(crate) fn dll_update_available(
    is_installed: bool,
    installed_version: &str,
    latest_tag: &str,
) -> bool {
    if !is_installed {
        return false;
    }
    let latest_norm = GithubReleaseManager::component_version_from_tag(latest_tag);
    if latest_norm.is_empty() || latest_norm.eq_ignore_ascii_case("n/a") {
        return false;
    }
    if installed_version.trim().is_empty() || installed_version.eq_ignore_ascii_case("n/a") {
        return true;
    }
    GithubReleaseManager::latest_is_newer_than(installed_version, latest_tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::steam_process::{decide_steam_gate, SteamGate};

    #[test]
    fn without_consent_a_closed_steam_is_left_alone() {
        assert_eq!(decide_steam_gate(false, false), SteamGate::Proceed);
    }

    #[test]
    fn consent_closes_whatever_is_still_running() {
        assert_eq!(decide_steam_gate(true, true), SteamGate::CloseSteam);
        // Steam can exit between the probe and the command: a game can outlive
        // it, and the popup promised to close the game too.
        assert_eq!(decide_steam_gate(false, true), SteamGate::CloseSteam);
    }

    #[test]
    fn an_open_steam_without_consent_is_refused_not_killed() {
        assert_eq!(decide_steam_gate(true, false), SteamGate::Refuse);
        // The refusal keeps the actionable legacy message the UI used before
        // the popup existed: users must still be told to close Steam.
        assert!(STEAM_RUNNING_ERROR.starts_with("Steam is currently running."));
        assert!(STEAM_RUNNING_ERROR.contains("Close Steam completely"));
    }

    #[test]
    fn select_dll_install_release_blocks_test_channel_downgrade() {
        // Older tdll-1.2.0 must NOT downgrade installed 1.5.0 / stable dll-1.5.0.
        let (chosen, _) = select_dll_install_release(
            Some("1.5.0"),
            Some(("tdll-1.2.0".to_string(), "test-url")),
            ("dll-1.5.0".to_string(), "stable-url"),
        );
        assert_eq!(chosen, "dll-1.5.0");

        // Newer tdll-1.6.0-rc1 is selected over stable dll-1.5.0.
        let (chosen, _) = select_dll_install_release(
            Some("1.5.0"),
            Some(("tdll-1.6.0".to_string(), "test-url")),
            ("dll-1.5.0".to_string(), "stable-url"),
        );
        assert_eq!(chosen, "tdll-1.6.0");
    }

    #[test]
    fn installed_dll_with_unknown_version_offers_update_instead_of_dead_end() {
        // Installed on disk (all 3 DLLs exist) but version is N/A (legacy build,
        // mismatched binaries, or unreadable PE resource): must offer Update so
        // the user is never stuck with a disabled "Updated" button.
        assert!(dll_update_available(true, "N/A", "dll-1.1.0"));
        assert!(dll_update_available(true, "N/A", "tdll-1.1.1"));
        assert!(dll_update_available(true, "", "dll-1.1.0"));

        // Not installed: must NOT flag an update (the button says "Install").
        assert!(!dll_update_available(false, "N/A", "dll-1.1.0"));

        // Invalid or empty remote tag must never flag an update.
        assert!(!dll_update_available(true, "N/A", ""));
        assert!(!dll_update_available(true, "N/A", "N/A"));

        // Known versions follow normal semver comparison.
        assert!(dll_update_available(true, "1.0.0", "dll-1.1.0"));
        assert!(!dll_update_available(true, "1.1.0", "dll-1.1.0"));
        assert!(!dll_update_available(true, "1.2.0", "dll-1.1.0"));
    }

    #[test]
    fn dll_progress_throttles_mid_download_and_always_reports_phase_boundaries() {
        assert_eq!(DllUpdatePhase::LookingUp.wire_name(), "looking-up");
        assert_eq!(DllUpdatePhase::Downloading.wire_name(), "downloading");
        assert_eq!(DllUpdatePhase::Verifying.wire_name(), "verifying");
        assert_eq!(DllUpdatePhase::Installing.wire_name(), "installing");

        // Non-download phases and the initial 0-byte download tick always report.
        assert!(should_report_dll_progress(
            DllUpdatePhase::LookingUp,
            0,
            None,
            0
        ));
        assert!(should_report_dll_progress(
            DllUpdatePhase::Downloading,
            0,
            Some(500_000),
            0
        ));
        // Mid-download below step threshold is suppressed.
        assert!(!should_report_dll_progress(
            DllUpdatePhase::Downloading,
            32_000,
            Some(500_000),
            0
        ));
        // Crossing the step threshold reports.
        assert!(should_report_dll_progress(
            DllUpdatePhase::Downloading,
            DLL_PROGRESS_STEP_BYTES,
            Some(500_000),
            0
        ));
        // Final byte always reports even if below the step delta.
        assert!(should_report_dll_progress(
            DllUpdatePhase::Downloading,
            500_000,
            Some(500_000),
            480_000
        ));
        assert!(should_report_dll_progress(
            DllUpdatePhase::Verifying,
            0,
            None,
            500_000
        ));
        assert!(should_report_dll_progress(
            DllUpdatePhase::Installing,
            0,
            None,
            500_000
        ));
    }
}
