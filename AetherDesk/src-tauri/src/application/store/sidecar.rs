//! Headless `--sidecar-add <app_id>` CLI entry point invoked by `AetherDLL`
//! when the user clicks the Steam Store "Add" button.
//!
//! Runs before Tauri's single-instance guard so games can be added even when
//! AetherDesk's GUI is closed. Uses the canonical provider priority order
//! (Hubcap -> LuaTools -> DepotBox -> Ryuu), acquires a per-app OS lock file
//! to serialize concurrent sidecar runs, and streams single-line NDJSON
//! progress events to stdout while logging full diagnostics to `desk.log`.

use super::concurrency::acquire_latest_package;
use super::installation::install_standard_package_headless;
use super::latest_download::acquire_depotbox_package;
use super::package_completion::{
    complete_hubcap_package, complete_third_party_package_with_hubcap_key,
    download_complete_luatools_package_with_hubcap_key,
};
use super::validation::{validate_authenticated_download, validate_steam_download_path};
use crate::application::acquisition::{
    global_registry, AcquisitionKind, AcquisitionPhase, AcquisitionProvider,
};
use crate::core::paths::LocalAppPaths;
use crate::core::settings::{AppSettings, SettingsManager};
use crate::providers::hubcap::HubcapClient;
use crate::providers::luatools_auth::LuaToolsAuth;
use crate::providers::ryuu::RyuuClient;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(50);
const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriorityProvider {
    Hubcap,
    LuaTools,
    DepotBox,
    Ryuu,
}

impl PriorityProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hubcap => "hubcap",
            Self::LuaTools => "luatools",
            Self::DepotBox => "depotbox",
            Self::Ryuu => "ryuu",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Hubcap => "Hubcap",
            Self::LuaTools => "LuaTools",
            Self::DepotBox => "DepotBox",
            Self::Ryuu => "Ryuu",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SidecarEvent {
    Phase {
        app_id: u32,
        phase: String,
        source: Option<String>,
        message: String,
    },
    Done {
        app_id: u32,
        ok: bool,
        source: Option<String>,
        message: String,
    },
}

/// Parses `--sidecar-add <app_id>` from CLI arguments.
///
/// - Returns `None` when the flag is absent.
/// - Returns `Some(Err(..))` when the value is missing, non-numeric, or `0`.
/// - Returns `Some(Ok(app_id))` for a valid positive Steam AppID.
pub fn parse_sidecar_add_arg<I, S>(args: I) -> Option<Result<u32, String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let pos = items.iter().position(|arg| arg == "--sidecar-add")?;
    let Some(raw_id) = items.get(pos + 1) else {
        return Some(Err(
            "--sidecar-add requires a positive numeric Steam AppID.".to_string(),
        ));
    };
    match raw_id.trim().parse::<u32>() {
        Ok(id) if id > 0 => Some(Ok(id)),
        _ => Some(Err(format!(
            "Invalid --sidecar-add value '{raw_id}': expected positive integer AppID."
        ))),
    }
}

/// Selects the highest-priority configured provider in canonical order:
/// Hubcap -> LuaTools -> DepotBox (when enabled) -> Ryuu.
pub fn select_priority_provider(
    settings: &AppSettings,
    luatools_signed_in: bool,
) -> Option<PriorityProvider> {
    if !settings.hubcap_api_key.trim().is_empty() {
        return Some(PriorityProvider::Hubcap);
    }
    if luatools_signed_in {
        return Some(PriorityProvider::LuaTools);
    }
    if settings.show_depotbox_source && !settings.depotbox_api_key.trim().is_empty() {
        return Some(PriorityProvider::DepotBox);
    }
    if !settings.ryuu_api_key.trim().is_empty() {
        return Some(PriorityProvider::Ryuu);
    }
    None
}

/// Formats one NDJSON line (without trailing newline) for stdout streaming.
pub fn format_event_line(event: &SidecarEvent) -> String {
    serde_json::to_string(event)
        .unwrap_or_else(|_| {
            r#"{"kind":"done","app_id":0,"ok":false,"source":null,"message":"serialize error"}"#
                .to_string()
        })
        .replace(['\r', '\n'], " ")
}

fn emit_event(event: &SidecarEvent) {
    let line = format_event_line(event);
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// RAII guard holding an exclusive OS advisory lock for one AppID.
pub struct SidecarAddLock {
    file: File,
}

impl SidecarAddLock {
    fn open_lock_file(state_dir: &Path, app_id: u32) -> Result<File, String> {
        fs::create_dir_all(state_dir)
            .map_err(|e| format!("create {}: {e}", state_dir.display()))?;
        let path = state_dir.join(format!("sidecar_add_{app_id}.lock"));
        OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))
    }

    pub fn try_acquire(state_dir: &Path, app_id: u32) -> Result<Option<Self>, String> {
        let file = Self::open_lock_file(state_dir, app_id)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(format!("lock sidecar_add_{app_id}.lock: {e}")),
        }
    }

    pub fn acquire_with_timeout(
        state_dir: &Path,
        app_id: u32,
        timeout: Duration,
    ) -> Result<Self, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(guard) = Self::try_acquire(state_dir, app_id)? {
                return Ok(guard);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Another add operation for App ID {app_id} is already in progress."
                ));
            }
            thread::sleep(LOCK_POLL_INTERVAL);
        }
    }
}

impl Drop for SidecarAddLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Runs a headless priority-source add for `app_id` and returns a process exit code.
pub fn run_headless_sidecar_add(app_id: u32) -> i32 {
    crate::core::logger::init_at(&LocalAppPaths::install_root());
    crate::desk_log_info!(
        "sidecar",
        "Starting headless sidecar add for {}",
        crate::core::logger::format_appid(app_id)
    );
    emit_event(&SidecarEvent::Phase {
        app_id,
        phase: "starting".to_string(),
        source: None,
        message: "Loading AetherDesk settings...".to_string(),
    });

    let state_dir = LocalAppPaths::state_dir();
    let _lock = match SidecarAddLock::acquire_with_timeout(&state_dir, app_id, LOCK_WAIT_TIMEOUT) {
        Ok(guard) => guard,
        Err(err) => {
            crate::desk_log_warn!(
                "sidecar",
                "Lock acquisition failed for app {}: {}",
                app_id,
                err
            );
            emit_event(&SidecarEvent::Done {
                app_id,
                ok: false,
                source: None,
                message: err,
            });
            return 1;
        }
    };

    let settings = match SettingsManager::headless().try_load() {
        Ok(settings) => settings,
        Err(err) => {
            crate::desk_log_error!(
                "sidecar",
                "Failed to load settings for app {}: {}",
                app_id,
                err
            );
            emit_event(&SidecarEvent::Done {
                app_id,
                ok: false,
                source: None,
                message: format!("Could not load AetherDesk settings: {err}"),
            });
            return 1;
        }
    };

    let steam_root = match crate::steam::resolve::resolve_steam_path(&settings.steam_path) {
        Ok(root) => root.display().to_string(),
        Err(err) => {
            let msg = err.message(&settings.steam_path);
            crate::desk_log_error!("sidecar", "Steam path invalid for app {}: {}", app_id, msg);
            emit_event(&SidecarEvent::Done {
                app_id,
                ok: false,
                source: None,
                message: msg,
            });
            return 1;
        }
    };

    let luatools_signed_in = LuaToolsAuth::new().status().signed_in;
    let Some(provider) = select_priority_provider(&settings, luatools_signed_in) else {
        let msg = "No download provider configured in AetherDesk Settings.".to_string();
        crate::desk_log_warn!("sidecar", "Add aborted for app {}: {}", app_id, msg);
        emit_event(&SidecarEvent::Done {
            app_id,
            ok: false,
            source: None,
            message: msg,
        });
        return 1;
    };

    crate::desk_log_info!(
        "sidecar",
        "Selected priority provider '{}' for {} (luatools_signed_in={})",
        provider.as_str(),
        crate::core::logger::format_appid(app_id),
        luatools_signed_in
    );
    emit_event(&SidecarEvent::Phase {
        app_id,
        phase: "downloading".to_string(),
        source: Some(provider.as_str().to_string()),
        message: format!("Adding via {}...", provider.display_name()),
    });

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let msg = format!("Could not start async runtime: {err}");
            crate::desk_log_error!("sidecar", "{}", msg);
            emit_event(&SidecarEvent::Done {
                app_id,
                ok: false,
                source: Some(provider.as_str().to_string()),
                message: msg,
            });
            return 1;
        }
    };

    let outcome = rt.block_on(execute_priority_add(
        app_id,
        &steam_root,
        &settings,
        provider,
    ));
    match outcome {
        Ok(message) => {
            crate::desk_log_info!(
                "sidecar",
                "Headless sidecar add succeeded for {} via {}: {}",
                crate::core::logger::format_appid(app_id),
                provider.as_str(),
                message
            );
            emit_event(&SidecarEvent::Done {
                app_id,
                ok: true,
                source: Some(provider.as_str().to_string()),
                message,
            });
            0
        }
        Err(err) => {
            crate::desk_log_error!(
                "sidecar",
                "Headless sidecar add failed for {} via {}: {}",
                crate::core::logger::format_appid(app_id),
                provider.as_str(),
                err
            );
            emit_event(&SidecarEvent::Done {
                app_id,
                ok: false,
                source: Some(provider.as_str().to_string()),
                message: err,
            });
            1
        }
    }
}

async fn execute_priority_add(
    app_id: u32,
    steam_path: &str,
    settings: &AppSettings,
    provider: PriorityProvider,
) -> Result<String, String> {
    let updates_on = settings.download_games_with_updates_on;
    let hubcap_key = settings.hubcap_api_key.trim();

    match provider {
        PriorityProvider::Hubcap => {
            validate_authenticated_download(hubcap_key, steam_path, "call Hubcap Manifest")?;
            let mut job = global_registry().start(
                app_id,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::Hubcap),
                "Starting Hubcap download...",
                None,
            )?;
            let _package_guard = acquire_latest_package(app_id).await?;
            let result = async {
                job.transition(
                    AcquisitionPhase::ResolvingSource,
                    "Validating Hubcap API key...",
                )?;
                let hubcap = HubcapClient::new(hubcap_key);
                if !hubcap.validate_api_key().await? {
                    return Err(
                        "Hubcap API key is not valid or is not allowed to make requests."
                            .to_string(),
                    );
                }
                job.transition(
                    AcquisitionPhase::DownloadingPackage,
                    "Downloading package from Hubcap...",
                )?;
                let mut package = hubcap.download_lua_package(app_id).await?;
                emit_event(&SidecarEvent::Phase {
                    app_id,
                    phase: "installing".to_string(),
                    source: Some("hubcap".to_string()),
                    message: "Installing manifests and Lua...".to_string(),
                });
                job.transition(
                    AcquisitionPhase::CompletingManifests,
                    "Checking and completing manifests...",
                )?;
                let cancel = job.cancel_token();
                complete_hubcap_package(app_id, steam_path, &mut package, hubcap_key, &cancel)
                    .await?;
                install_standard_package_headless(
                    updates_on, app_id, steam_path, package, "Hubcap", &mut job,
                )
                .await
            }
            .await;
            job.finish(result, "Hubcap download completed.")
        }
        PriorityProvider::LuaTools => {
            validate_steam_download_path(steam_path)?;
            let mut job = global_registry().start(
                app_id,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::LuaTools),
                "Starting LuaTools download...",
                None,
            )?;
            let _package_guard = acquire_latest_package(app_id).await?;
            let result = async {
                let package = download_complete_luatools_package_with_hubcap_key(
                    hubcap_key, app_id, steam_path, None, &mut job,
                )
                .await?;
                emit_event(&SidecarEvent::Phase {
                    app_id,
                    phase: "installing".to_string(),
                    source: Some("luatools".to_string()),
                    message: "Installing manifests and Lua...".to_string(),
                });
                install_standard_package_headless(
                    updates_on, app_id, steam_path, package, "LuaTools", &mut job,
                )
                .await
            }
            .await;
            job.finish(result, "LuaTools download completed.")
        }
        PriorityProvider::DepotBox => {
            let api_key = settings.depotbox_api_key.trim();
            validate_authenticated_download(api_key, steam_path, "call DepotBox")?;
            let mut job = global_registry().start(
                app_id,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::DepotBox),
                "Starting DepotBox download...",
                None,
            )?;
            let result = async {
                let (_job_guard, mut package) =
                    acquire_depotbox_package(app_id, api_key, &mut job).await?;
                emit_event(&SidecarEvent::Phase {
                    app_id,
                    phase: "installing".to_string(),
                    source: Some("depotbox".to_string()),
                    message: "Installing manifests and Lua...".to_string(),
                });
                job.transition(
                    AcquisitionPhase::CompletingManifests,
                    "Checking and completing manifests...",
                )?;
                let cancel = job.cancel_token();
                complete_third_party_package_with_hubcap_key(
                    hubcap_key,
                    app_id,
                    steam_path,
                    &mut package,
                    "DepotBox",
                    &cancel,
                )
                .await?;
                install_standard_package_headless(
                    updates_on, app_id, steam_path, package, "DepotBox", &mut job,
                )
                .await
            }
            .await;
            job.finish(result, "DepotBox download completed.")
        }
        PriorityProvider::Ryuu => {
            let api_key = settings.ryuu_api_key.trim();
            validate_authenticated_download(api_key, steam_path, "call Ryuu")?;
            let mut job = global_registry().start(
                app_id,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::Ryuu),
                "Starting Ryuu download...",
                None,
            )?;
            let _package_guard = acquire_latest_package(app_id).await?;
            let result = async {
                job.transition(
                    AcquisitionPhase::DownloadingPackage,
                    "Downloading package from Ryuu...",
                )?;
                let mut package = RyuuClient::new(api_key.to_string())
                    .download_lua_package(app_id)
                    .await?;
                emit_event(&SidecarEvent::Phase {
                    app_id,
                    phase: "installing".to_string(),
                    source: Some("ryuu".to_string()),
                    message: "Installing manifests and Lua...".to_string(),
                });
                job.transition(
                    AcquisitionPhase::CompletingManifests,
                    "Checking and completing manifests...",
                )?;
                let cancel = job.cancel_token();
                complete_third_party_package_with_hubcap_key(
                    hubcap_key,
                    app_id,
                    steam_path,
                    &mut package,
                    "Ryuu",
                    &cancel,
                )
                .await?;
                install_standard_package_headless(
                    updates_on, app_id, steam_path, package, "Ryuu", &mut job,
                )
                .await
            }
            .await;
            job.finish(result, "Ryuu download completed.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parse_sidecar_add_arg_handles_valid_and_invalid_inputs() {
        assert!(parse_sidecar_add_arg(["AetherDesk.exe"]).is_none());
        assert_eq!(
            parse_sidecar_add_arg(["AetherDesk.exe", "--sidecar-add", "730"]),
            Some(Ok(730))
        );
        assert!(parse_sidecar_add_arg(["AetherDesk.exe", "--sidecar-add"])
            .unwrap()
            .is_err());
        assert!(
            parse_sidecar_add_arg(["AetherDesk.exe", "--sidecar-add", "0"])
                .unwrap()
                .is_err()
        );
        assert!(
            parse_sidecar_add_arg(["AetherDesk.exe", "--sidecar-add", "abc"])
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn select_priority_provider_follows_canonical_order() {
        let mut settings = AppSettings::default();
        assert_eq!(select_priority_provider(&settings, false), None);

        settings.ryuu_api_key = "ryuu-key".into();
        assert_eq!(
            select_priority_provider(&settings, false),
            Some(PriorityProvider::Ryuu)
        );

        // DepotBox is skipped unless explicitly enabled in settings.
        settings.depotbox_api_key = "depotbox-key".into();
        settings.show_depotbox_source = false;
        assert_eq!(
            select_priority_provider(&settings, false),
            Some(PriorityProvider::Ryuu)
        );

        settings.show_depotbox_source = true;
        assert_eq!(
            select_priority_provider(&settings, false),
            Some(PriorityProvider::DepotBox)
        );

        assert_eq!(
            select_priority_provider(&settings, true),
            Some(PriorityProvider::LuaTools)
        );

        // Whitespace-only Hubcap key must not beat LuaTools.
        settings.hubcap_api_key = "   ".into();
        assert_eq!(
            select_priority_provider(&settings, true),
            Some(PriorityProvider::LuaTools)
        );

        settings.hubcap_api_key = "hubcap-key".into();
        assert_eq!(
            select_priority_provider(&settings, true),
            Some(PriorityProvider::Hubcap)
        );
    }

    #[test]
    fn format_event_line_produces_single_line_valid_json() {
        let line = format_event_line(&SidecarEvent::Phase {
            app_id: 730,
            phase: "downloading".into(),
            source: Some("hubcap".into()),
            message: "Downloading\nfrom Hubcap".into(),
        });
        assert!(!line.contains('\n'));
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["kind"], "phase");
        assert_eq!(parsed["app_id"], 730);
        assert_eq!(parsed["phase"], "downloading");
        assert_eq!(parsed["source"], "hubcap");

        let done = format_event_line(&SidecarEvent::Done {
            app_id: 730,
            ok: true,
            source: Some("hubcap".into()),
            message: "Added".into(),
        });
        let parsed_done: serde_json::Value = serde_json::from_str(&done).unwrap();
        assert_eq!(parsed_done["kind"], "done");
        assert_eq!(parsed_done["ok"], true);
    }

    #[test]
    fn sidecar_add_lock_serializes_same_app_and_allows_distinct_apps() {
        let tmp = TempDir::new().unwrap();
        let lock_730 = SidecarAddLock::try_acquire(tmp.path(), 730)
            .unwrap()
            .expect("first lock for 730 should succeed");

        assert!(SidecarAddLock::try_acquire(tmp.path(), 730)
            .unwrap()
            .is_none());
        assert!(
            SidecarAddLock::acquire_with_timeout(tmp.path(), 730, Duration::from_millis(60))
                .is_err()
        );

        let lock_440 = SidecarAddLock::try_acquire(tmp.path(), 440)
            .unwrap()
            .expect("lock for another app should succeed concurrently");

        drop(lock_730);
        let lock_730_again = SidecarAddLock::try_acquire(tmp.path(), 730)
            .unwrap()
            .expect("lock after drop should succeed");

        drop(lock_440);
        drop(lock_730_again);
    }
}
