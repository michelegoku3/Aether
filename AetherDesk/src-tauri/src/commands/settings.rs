use tauri::Emitter;

use crate::core::error::{codes, DeskError};
use crate::core::settings::{load_settings, AppSettings, SettingsManager};
use crate::providers::hubcap::key_status::{key_fingerprint_hex, HubcapKeyState};
use crate::providers::hubcap::HubcapClient;
use crate::providers::hubcap_generation::{
    usage_snapshot_is_fresh, usage_snapshot_slot, UsageSnapshot, MAX_WORKSHOP_GENERATIONS_PER_DAY,
};
use crate::providers::luatools_auth::{LuaToolsAuth, LuaToolsAuthStatus};

#[tauri::command]
pub fn get_settings(app: tauri::AppHandle) -> Result<AppSettings, String> {
    SettingsManager::new(&app).try_load()
}

/// Read-only health of the stored settings (fresh install vs. corrupt
/// fallback to safe defaults). The Settings view banners the corrupt case.
#[tauri::command]
pub fn get_settings_health(
    app: tauri::AppHandle,
) -> Result<crate::core::settings::SettingsLoadFlags, String> {
    Ok(SettingsManager::new(&app).load_reported().1)
}

/// Other local Steam accounts remembered in `loginusers.vdf`, for the
/// cosmetic library-owner picker (persona shown in "From the library of ...").
/// The currently active login is excluded so it cannot select itself. A
/// missing or unreadable file returns an empty list, never an error.
#[tauri::command]
pub fn get_steam_accounts(
    app: tauri::AppHandle,
) -> Result<Vec<crate::steam::loginusers::SteamAccount>, String> {
    let settings = SettingsManager::new(&app).try_load()?;
    let (accounts, active) =
        crate::steam::loginusers::read_other_configured_accounts(&settings.steam_path);
    if let Some((ref active_id, source)) = active {
        crate::desk_log_debug!(
            "settings",
            "Library-owner picker: excluded active Steam account {} (source={}), offering {} other account(s)",
            active_id,
            source,
            accounts.len()
        );
    } else {
        crate::desk_log_debug!(
            "settings",
            "Library-owner picker: active Steam account unknown, offering {} account(s)",
            accounts.len()
        );
    }
    Ok(accounts)
}

#[tauri::command]
pub async fn save_settings(
    app: tauri::AppHandle,
    settings: AppSettings,
    base: AppSettings,
) -> Result<AppSettings, String> {
    let manager = SettingsManager::new(&app);
    let previous_result = manager.try_load();
    // A corrupt store has no trustworthy base to merge against: the form the
    // user just reviewed wins over garbage (quarantined aside, never deleted).
    let previous_healthy = previous_result.is_ok();
    let previous = previous_result.unwrap_or_default();
    let candidate = if previous_healthy {
        crate::core::settings::merge_settings(&base, &settings, &previous)?
    } else {
        settings.clone()
    };
    if candidate.download_games_with_updates_on {
        if candidate.hubcap_api_key.trim().is_empty() {
            return Err(DeskError::coded(
                codes::HUBCAP_KEY_REQUIRED_FOR_UPDATES,
                "enable updates only with a valid active Hubcap key",
            ));
        }
        let active = HubcapClient::new_quiet(&candidate.hubcap_api_key)
            .validate_api_key()
            .await
            .map_err(|e| DeskError::coded(codes::HUBCAP_KEY_REQUIRED_FOR_UPDATES, e))?;
        if !active {
            return Err(DeskError::coded(
                codes::HUBCAP_KEY_REQUIRED_FOR_UPDATES,
                "the Hubcap key is not active",
            ));
        }
    }
    manager.update_or_reset("ui-patch", |current| {
        if previous_healthy {
            let next = crate::core::settings::merge_settings(&base, &settings, current)?;
            if next.download_games_with_updates_on
                && (!candidate.download_games_with_updates_on
                    || next.hubcap_api_key != candidate.hubcap_api_key)
            {
                return Err(DeskError::coded(
                    codes::SETTINGS_CONFLICT,
                    "update policy/key changed during validation; retry",
                ));
            }
            *current = next;
        } else {
            *current = candidate.clone();
        }
        Ok(())
    })?;
    apply_post_save_effects(&app, &previous.steam_path)?;
    manager.try_load()
}

#[tauri::command]
pub fn reset_settings_to_defaults(app: tauri::AppHandle) -> Result<AppSettings, String> {
    let manager = SettingsManager::new(&app);
    let mut previous_root = String::new();
    manager
        .update_or_reset("reset-defaults", |current| {
            previous_root = current.steam_path.clone();
            let defaults = AppSettings {
                antivirus_exclusion_done: current.antivirus_exclusion_done,
                download_updates_default_off_migrated: current
                    .download_updates_default_off_migrated,
                ..AppSettings::default()
            };
            *current = defaults;
            Ok(())
        })
        .map(|(settings, _recovered)| settings)?;
    apply_post_save_effects(&app, &previous_root)?;
    manager.try_load()
}

/// Serialize side effects and re-read the committed truth, never an older
/// command's snapshot. A failed effect is reported as a PARTIAL save.
fn apply_post_save_effects(app: &tauri::AppHandle, previous_root: &str) -> Result<(), String> {
    static EFFECTS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut last_root = EFFECTS.lock().map_err(|_| "Settings effects unavailable")?;
    let settings = SettingsManager::new(app).try_load()?;
    if last_root.as_deref().unwrap_or(previous_root).trim() != settings.steam_path.trim() {
        crate::core::library_events::reconfigure_library_watch(app, &settings.steam_path);
        crate::core::library_events::notify_lua_changed(
            app,
            crate::core::library_events::LibraryChangeOrigin::Settings,
            std::iter::empty::<u32>(),
        );
    }
    *last_root = Some(settings.steam_path.clone());
    crate::core::migration::ensure_aethercore_bridge(app);
    if let Err(e) = crate::core::custom_css::apply_window_icon(app) {
        crate::desk_log_warn!("settings", "Window icon apply after commit failed: {}", e);
    }
    for path in crate::core::presence_config::aethercore_toml_paths(app) {
        crate::core::config_document::set_value(
            &path,
            "presence",
            "custom_game_name",
            toml_edit::Value::from(settings.custom_game_name.as_str()),
        )
        .map_err(|e| format!("Settings committed, DLL configuration sync incomplete: {e}"))?;
        crate::core::library_banner_config::sync_library_config(&path, &settings)
            .map_err(|e| format!("Settings committed, DLL configuration sync incomplete: {e}"))?;
        crate::core::config_document::set_value(
            &path,
            "steam_store",
            "add_button",
            toml_edit::Value::from(settings.steam_store_add_button),
        )
        .map_err(|e| format!("Settings committed, DLL configuration sync incomplete: {e}"))?;
        let auto_backup_active = settings.cloud_auto_sync_on_exit
            && crate::external_tools::catalog::inspect_status(
                crate::external_tools::catalog::ExternalToolId::Ludusavi,
            )
            .state
                == crate::external_tools::catalog::ExternalToolState::Ready;
        crate::core::cloud_config::set_auto_sync_on_exit_in_toml(&path, auto_backup_active)
            .map_err(|e| format!("Settings committed, DLL configuration sync incomplete: {e}"))?;
    }
    if settings.steam_store_add_button {
        ensure_steam_cdp_marker_junction(&settings.steam_path);
    }
    Ok(())
}

/// Ensures `<steam_path>\.cef-enable-remote-debugging` exists as an NTFS
/// junction pointing to a nonexistent target so Steam enables CEF CDP on the
/// very next launch (and Millennium's `std::filesystem::exists` leaves it
/// untouched). Non-fatal: AetherCore also creates it at startup as a fallback.
#[cfg(windows)]
fn ensure_steam_cdp_marker_junction(steam_path: &str) {
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let trimmed = steam_path.trim();
    if trimmed.is_empty() {
        return;
    }
    let root = Path::new(trimmed);
    if !root.is_dir() {
        return;
    }
    let marker = root.join(".cef-enable-remote-debugging");
    if std::fs::symlink_metadata(&marker).is_ok() {
        return;
    }
    let marker_str = marker.to_string_lossy();
    let status = Command::new("cmd.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "/C",
            "mklink",
            "/J",
            marker_str.as_ref(),
            r"C:\Aether\NonexistentCdpMarkerTarget",
        ])
        .status();
    match status {
        Ok(s) if s.success() => {
            crate::desk_log_info!(
                "settings",
                "Created Steam CDP marker junction at {}",
                marker.display()
            );
        }
        Ok(s) => {
            crate::desk_log_warn!(
                "settings",
                "mklink /J for Steam CDP marker exited with {:?}",
                s.code()
            );
        }
        Err(e) => {
            crate::desk_log_warn!(
                "settings",
                "Failed to spawn mklink for Steam CDP marker: {}",
                e
            );
        }
    }
}

#[cfg(not(windows))]
fn ensure_steam_cdp_marker_junction(_steam_path: &str) {}

#[tauri::command]
pub async fn validate_hubcap_key(api_key: String) -> Result<bool, String> {
    if api_key.trim().is_empty() {
        return Err("API Key cannot be empty".to_string());
    }

    crate::desk_log_info!(
        "settings",
        "Validating Hubcap API key with hubcapmanifest.com..."
    );
    let res = HubcapClient::new_quiet(&api_key).validate_api_key().await;
    match &res {
        Ok(true) => crate::desk_log_info!("settings", "Hubcap API key validated successfully"),
        Ok(false) => crate::desk_log_warn!(
            "settings",
            "Hubcap API key validation returned false (invalid key)"
        ),
        Err(e) => crate::desk_log_error!(
            "settings",
            "Hubcap API key validation request failed: {}",
            e
        ),
    }
    res
}

/// How long the Hubcap usage counters are believed before asking again.
///
/// `/status/{id}` is a metadata endpoint (it does not count against the daily
/// generation quota), but the account is rate-limited: in a real session log
/// Desk issued the same request twice within 64 ms — the startup badge and the
/// Settings mount — and the provider answered `429 Too Many Requests`. The
/// number only moves when a generation runs, so a minute of reuse is free.
/// (Successful generations invalidate the slot outright; the TTL only covers
/// the quiet periods between them.)
const USAGE_SNAPSHOT_TTL: std::time::Duration = std::time::Duration::from_secs(60);

fn usage_defaults() -> serde_json::Value {
    serde_json::json!({
        "usage": 0,
        "limit": 25,
        "workshopLimit": MAX_WORKSHOP_GENERATIONS_PER_DAY,
        "reset": "midnight EST",
        "active": null,
        "reason": null
    })
}

#[tauri::command]
pub async fn get_hubcap_usage(
    api_key: String,
    quiet: Option<bool>,
) -> Result<serde_json::Value, String> {
    if api_key.trim().is_empty() {
        return Ok(usage_defaults());
    }
    // A Settings save that already told the user "not active" refreshes the
    // badge without publishing the global warning again: the inline message is
    // the feedback for that action, and a modal on top of it is noise.
    let quiet = quiet.unwrap_or(false);

    // Serializing the callers is what makes the second one reuse the first
    // one's answer instead of repeating the request: whoever waits here finds
    // a fresh snapshot and returns immediately.
    let slot = usage_snapshot_slot();
    let mut cached = slot.lock().await;

    if let Some(snapshot) = cached.as_ref() {
        if usage_snapshot_is_fresh(
            snapshot,
            &api_key,
            std::time::Instant::now(),
            USAGE_SNAPSHOT_TTL,
        ) {
            crate::desk_log_debug!("settings", "Hubcap usage served from session cache");
            return Ok(snapshot.payload.clone());
        }
    }

    let previous = cached.as_ref().map(|snapshot| snapshot.payload.clone());
    let same_key_as_previous = cached
        .as_ref()
        .map(|snapshot| snapshot.api_key == api_key)
        .unwrap_or(false);

    let status = if quiet {
        HubcapClient::new_quiet(&api_key).check_key_status().await
    } else {
        HubcapClient::new(&api_key).check_key_status().await
    };

    if status.state == HubcapKeyState::Unknown {
        // A stale number beats a fabricated zero: the badge would otherwise
        // claim "0/25 used" precisely when the provider is unreachable
        // (rate-limited, offline), which reads as "nothing was used". The
        // definitive warning is never overwritten by this unknown answer.
        if same_key_as_previous {
            if let Some(payload) = previous {
                crate::desk_log_warn!(
                    "settings",
                    "Hubcap usage request failed; serving the last known snapshot: {}",
                    status.reason_str().unwrap_or("unknown")
                );
                return Ok(payload);
            }
        }
        crate::desk_log_warn!(
            "settings",
            "Hubcap usage request failed; returning local quota defaults: {}",
            status.reason_str().unwrap_or("unknown")
        );
        let mut payload = usage_defaults();
        payload["reason"] = serde_json::json!(status.reason_str());
        payload["keyFingerprint"] = serde_json::json!(key_fingerprint_hex(&api_key));
        return Ok(payload);
    }

    let limit = status.limit.unwrap_or(25);
    let usage = status.usage.unwrap_or(0);
    let payload = serde_json::json!({
        "usage": usage,
        "limit": limit,
        "workshopLimit": MAX_WORKSHOP_GENERATIONS_PER_DAY,
        "reset": "midnight EST",
        "active": status.active(),
        "reason": status.reason_str(),
        "keyFingerprint": key_fingerprint_hex(&api_key)
    });
    *cached = Some(UsageSnapshot {
        api_key,
        fetched: std::time::Instant::now(),
        payload: payload.clone(),
    });
    Ok(payload)
}

#[tauri::command]
pub fn get_luatools_auth_status() -> Result<LuaToolsAuthStatus, String> {
    Ok(LuaToolsAuth::new().status())
}

#[tauri::command]
pub async fn get_luatools_usage() -> Result<crate::providers::luatools::LuaToolsUsage, String> {
    crate::providers::luatools::LuaToolsClient::new()
        .fetch_usage()
        .await
}

#[tauri::command]
pub async fn sign_in_luatools() -> Result<LuaToolsAuthStatus, String> {
    crate::desk_log_info!("luatools", "Starting LuaTools Discord PKCE sign-in");
    let result = LuaToolsAuth::new().sign_in().await;
    match &result {
        Ok(status) => crate::desk_log_info!(
            "luatools",
            "LuaTools sign-in completed for {}",
            status
                .display_name
                .as_deref()
                .or(status.email.as_deref())
                .unwrap_or("account")
        ),
        Err(error) if error == "LuaTools sign-in cancelled" => {
            crate::desk_log_info!("luatools", "LuaTools sign-in cancelled");
        }
        Err(error) => crate::desk_log_error!("luatools", "LuaTools sign-in failed: {}", error),
    }
    result
}

#[tauri::command]
pub fn cancel_luatools_sign_in() {
    LuaToolsAuth::cancel_sign_in();
    crate::desk_log_info!("luatools", "LuaTools OAuth sign-in cancelled by user");
}

#[tauri::command]
pub async fn sign_in_luatools_with_code(code: String) -> Result<LuaToolsAuthStatus, String> {
    crate::desk_log_info!("luatools", "Redeeming privacy-oriented @Luie login code");
    let result = LuaToolsAuth::new().sign_in_with_code(&code).await;
    match &result {
        Ok(_) => crate::desk_log_info!("luatools", "LuaTools code sign-in completed"),
        Err(error) => crate::desk_log_error!("luatools", "LuaTools code sign-in failed: {}", error),
    }
    result
}

#[tauri::command]
pub fn sign_out_luatools() -> Result<(), String> {
    LuaToolsAuth::new().sign_out()?;
    crate::desk_log_info!("luatools", "LuaTools session removed");
    Ok(())
}

#[tauri::command]
pub async fn clear_app_caches(app: tauri::AppHandle) -> Result<String, String> {
    let report = crate::core::cache_reset::clear_all().await?;
    crate::desk_log_info!(
        "settings",
        "Cleared {} cache files and {} in-memory entries",
        report.files,
        report.memory
    );
    if let Err(error) = app.emit(
        "cache://cleared",
        serde_json::json!({ "files": report.files, "memory": report.memory }),
    ) {
        crate::desk_log_warn!("settings", "cache-clear event failed: {}", error);
    }
    Ok(format!(
        "Cleared {} cache files and {} in-memory entries.",
        report.files, report.memory
    ))
}

#[tauri::command]
pub fn open_webview_devtools(app: tauri::AppHandle) -> Result<(), String> {
    use tauri::Manager;
    // Gate on the persisted opt-in: the Settings UI saves the flag before
    // invoking, so the legitimate flow is unaffected while programmatic callers
    // without the user's explicit toggle are refused.
    if !load_settings(&app).enable_webview_devtools {
        return Err(
            "WebView devtools are disabled. Enable them in Settings → Aether first.".to_string(),
        );
    }
    let Some(window) = app.get_webview_window("main") else {
        return Err("Main WebView window was not found.".to_string());
    };
    window.open_devtools();
    Ok(())
}

/// Closes the WebView devtools. Ungated on purpose: closing can never widen
/// any attack surface, and the toggle-OFF path must work even if the saved
/// setting somehow disagrees with the checkbox.
#[tauri::command]
pub fn close_webview_devtools(app: tauri::AppHandle) -> Result<(), String> {
    use tauri::Manager;
    let Some(window) = app.get_webview_window("main") else {
        return Err("Main WebView window was not found.".to_string());
    };
    window.close_devtools();
    Ok(())
}
