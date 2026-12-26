//! UCOnline2 engine facade: plan, enable, disable, state.
//!
//! Composes detection + bundle + deploy/revert + state into a single pure API
//! (no Tauri dependency), used by the commands in `commands/online.rs`.

use crate::online::bundle::Uco2Bundle;
use crate::online::deploy;
use crate::online::detect::{overlay_target, GameInspector};
use crate::online::revert;
use crate::online::state::OnlineStateStore;
use crate::online::types::{
    Conflict, DetectionReport, OnlineActionResult, OnlineEnableRequest, OnlinePlan,
    OnlineStateKind, OnlineStatus, Prerequisites,
};
use std::path::Path;

pub struct OnlineEngine;

impl OnlineEngine {
    /// Activation plan: fresh detection + prerequisites + current state.
    /// No disk effects.
    pub fn plan(
        app_id: u32,
        game_root: &Path,
        bundle: &Result<Uco2Bundle, String>,
        state_path: &Path,
    ) -> Result<OnlinePlan, String> {
        let detection = inspect(game_root)?;

        let (bundle_ok, bundle_version) = match bundle {
            Ok(bundle) => (true, bundle.version()),
            Err(_) => (false, None),
        };
        let steam_api_dir_writable = if detection.steam_api_paths.is_empty() {
            detection
                .steam_api_dir
                .as_deref()
                .map(probe_writable)
                .unwrap_or(false)
        } else {
            detection
                .steam_api_paths
                .iter()
                .all(|path| path.parent().map(probe_writable).unwrap_or(false))
        };

        let mut errors = Vec::new();
        if let Err(bundle_error) = bundle {
            errors.push(bundle_error.clone());
        }
        if detection.steam_api_dir.is_none() {
            errors
                .push("No place found for steam_api(64).dll (engine not recognized).".to_string());
        } else if !steam_api_dir_writable {
            errors.push(
                "The game folder is not writable. Run AetherDesk as administrator.".to_string(),
            );
        }

        let store = OnlineStateStore::load(state_path);
        let current = store.get(app_id).cloned();

        let notices = build_notices(&detection, bundle.as_ref().ok(), current.as_ref());

        crate::desk_log_debug!(
            "online",
            "sm=uco2_plan app={} bundle_ok={} bundle_ver={:?} deployed_ver={:?} writable={} notices={} errors={}",
            app_id,
            bundle_ok,
            bundle_version,
            current.as_ref().and_then(|r| r.bundle_version.as_deref()),
            steam_api_dir_writable,
            notices.len(),
            errors.len()
        );

        Ok(OnlinePlan {
            detection,
            prerequisites: Prerequisites {
                bundle_ok,
                bundle_version,
                steam_api_dir_writable,
                errors,
            },
            current,
            notices,
        })
    }

    /// Enable UCOnline2 on a game (transactional, idempotent deploy).
    pub fn enable(
        app_id: u32,
        game_root: &Path,
        bundle: &Uco2Bundle,
        request: &OnlineEnableRequest,
        backup_root: &Path,
        state_path: &Path,
    ) -> Result<OnlineActionResult, String> {
        let detection = inspect(game_root)?;
        let record = deploy::deploy(app_id, &detection, bundle, request, backup_root, state_path)?;

        Ok(OnlineActionResult {
            success: true,
            message: format!(
                "Online enabled for app {} (ogAppId={}, spoof={}, backends: {}).",
                app_id,
                record.og_app_id,
                record.spoof_app_id,
                if record.backends_deployed.is_empty() {
                    "none".to_string()
                } else {
                    record.backends_deployed.join(", ")
                }
            ),
            record: Some(record),
            confirmation_required: false,
            warning: None,
        })
    }

    /// Disable UCOnline2 (journal rollback, idempotent).
    ///
    /// `confirm_cleanup` authorizes removing known UCO2 files when the recovery
    /// journal is gone; without it the call reports `confirmation_required`.
    pub fn disable(
        app_id: u32,
        backup_root: &Path,
        state_path: &Path,
        game_root: Option<&Path>,
        confirm_cleanup: bool,
    ) -> Result<OnlineActionResult, String> {
        match revert::disable(app_id, backup_root, state_path, game_root, confirm_cleanup)? {
            revert::DisableOutcome::ConfirmationRequired { message } => Ok(OnlineActionResult {
                success: false,
                message,
                record: None,
                confirmation_required: true,
                warning: None,
            }),
            revert::DisableOutcome::Done { message, warning } => Ok(OnlineActionResult {
                success: true,
                message,
                record: None,
                confirmation_required: false,
                warning,
            }),
        }
    }

    /// Reconciled state (record + files on disk).
    pub fn status(app_id: u32, state_path: &Path) -> OnlineStatus {
        let store = OnlineStateStore::load(state_path);
        let record = store.get(app_id).cloned();
        let state = match &record {
            None => OnlineStateKind::NotConfigured,
            Some(record) => {
                let ini_exists = record.ini_path.is_file();
                let missing_dlls: Vec<&Path> = record
                    .effective_steam_api_paths()
                    .into_iter()
                    .filter(|path| !path.is_file())
                    .collect();
                if ini_exists && missing_dlls.is_empty() {
                    OnlineStateKind::Enabled
                } else {
                    crate::desk_log_warn!(
                        "online",
                        "sm=uco2_status app={} state=broken ini_exists={} missing_dlls={:?}",
                        app_id,
                        ini_exists,
                        missing_dlls
                    );
                    OnlineStateKind::Broken
                }
            }
        };
        OnlineStatus { state, record }
    }
}

fn inspect(game_root: &Path) -> Result<DetectionReport, String> {
    GameInspector::inspect(game_root).map_err(|error| error.to_string())
}

/// Merges detection warnings with operational notes into the single ⚠ group
/// the UI shows, deduplicated.
fn build_notices(
    detection: &DetectionReport,
    bundle: Option<&Uco2Bundle>,
    current: Option<&crate::online::types::OnlineRecord>,
) -> Vec<String> {
    let mut notices = detection.warnings.clone();

    if crate::online::foreign::has_ofme(&detection.conflicts) {
        notices.push(
            "online-fix.me / SteamFix files are in this folder. UCO2 Enable is blocked \
             until they are removed — the two Spacewar stacks cannot share a process."
                .to_string(),
        );
    } else if detection
        .conflicts
        .iter()
        .any(|c| matches!(c, Conflict::ColdClientLoader(_)))
    {
        notices.push(
            "A competing Steam client loader (steamclient64.ini) was detected: \
             it will be moved into the AetherDesk backup if you enable UCO2."
                .to_string(),
        );
    }

    if detection.backends.eos {
        notices.push(
            "EOS detected: EOS_custom ships built-in default Epic credentials and works \
             out of the box. Custom Epic app credentials or KeepGameApp are optional."
                .to_string(),
        );
    }
    if detection.backends.has_photon() {
        notices.push(
            "Photon detected: enable KeepGameApp (anonymous auth on the game's own app) \
             or provide your Photon app GUIDs (Realtime/Fusion and Voice when present)."
                .to_string(),
        );
    }
    if detection.backends.playfab && detection.backends.coherence {
        notices.push(
            "PlayFab detected alongside coherence: leave TitleId empty unless testing \
             proves PlayFab is required."
                .to_string(),
        );
    } else if detection.backends.playfab {
        notices.push(
            "PlayFab is the matchmaking backend: enable KeepGameTitle, or use the same \
             TitleId across players (SHARED uses community title 1D861F)."
                .to_string(),
        );
    }
    if detection.backends.coherence {
        notices.push(
            "coherence detected: a runtime key is required (your own project with the \
             schema uploaded, or the shared community project)."
                .to_string(),
        );
    }
    if detection.steamless_applied {
        notices.push(
            "Steamless already processed one of the game executables: no conflict with \
             UCOnline2."
                .to_string(),
        );
    }
    if detection.steamstub_detected && !detection.steamless_applied {
        notices.push(
            "SteamStub detected on the executable: unpack it with Aether's Steamless tool \
             (GetStubbedLol is disabled under Aether to avoid runtime conflicts)."
                .to_string(),
        );
    }

    match overlay_target(detection) {
        Ok(target) => {
            if bundle.is_some_and(|item| item.overlay_proxy_dll().is_none()) {
                notices.push(
                    "Early overlay proxy is not in this UCOnline2 bundle: Shift+Tab may \
                     be missing on engines that init graphics before steam_api."
                        .to_string(),
                );
            } else if !target.inferred {
                notices.push(
                    "Executable imports could not confirm winmm.dll or version.dll (packed \
                     or hidden); falling back to version.dll for the early overlay proxy."
                        .to_string(),
                );
            }
        }
        Err(reason) if reason.contains("Phasmophobia") => {
            notices.push(reason.to_string());
        }
        Err(_) => {}
    }

    if !detection.x86_steam_api_paths.is_empty()
        && bundle.is_some_and(|item| {
            !item
                .steam_api_dll(crate::online::types::GameArch::X86)
                .is_file()
        })
    {
        notices.push(format!(
            "{} 32-bit steam_api.dll file(s) were found, but the x86 UCOnline2 build is \
             missing from the bundle, so they will be left untouched.",
            detection.x86_steam_api_paths.len()
        ));
    }

    if let (Some(record), Some(active_bundle)) = (current, bundle) {
        if record.bundle_version.as_deref() != active_bundle.version().as_deref() {
            notices.push(format!(
                "Deployed UCO2 {} — bundle is {}. Enable again to update the files.",
                record.bundle_version.as_deref().unwrap_or("unknown"),
                active_bundle.version().as_deref().unwrap_or("unknown"),
            ));
        }
    }

    notices
}

/// Write probe: creates and removes a temp file in the directory.
///
/// When the directory does not exist yet (convention fallback for games
/// without a steam_api(64).dll), it walks up to the first existing ancestor
/// and checks writability there — deploy will create it with `create_dir_all`.
fn probe_writable(dir: &Path) -> bool {
    let mut candidate = dir.to_path_buf();
    loop {
        if candidate.is_dir() {
            let probe = candidate.join(".aetherdesk_write_probe");
            if std::fs::write(&probe, b"probe").is_ok() {
                let _ = std::fs::remove_file(&probe);
                return true;
            }
            return false;
        }
        match candidate.parent() {
            Some(parent) => candidate = parent.to_path_buf(),
            None => return false,
        }
    }
}
