use serde::Serialize;
use std::time::Instant;
use tauri::{AppHandle, Emitter};

use super::command_steam_path;
use crate::manifest::pins::LuaManifestPins;
use crate::versioning::model::{ApplyVersionReport, BuildInfo, SavedBuild};
use crate::versioning::service::VersionService;

/// Progress event emitted while `apply_game_version` runs. Payload mirrors the
/// model types in camelCase.
const PROGRESS_EVENT: &str = "versioning://progress";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionProgressEvent {
    app_id: u32,
    build_id: u64,
    step: u8,
    message: String,
}

fn build_service(app: &AppHandle) -> VersionService {
    let settings = crate::core::settings::load_settings(app);
    let token = crate::versioning::sources::resolve_build_details_token(Some(
        &settings.build_details_token,
    ));
    VersionService::with_token(&token)
}

fn validate_app_build(app_id: u32, build_id: u64) -> Result<(), String> {
    if app_id == 0 {
        return Err("A valid Steam App ID is required".to_string());
    }
    // Steam build IDs are always 7+ digits.
    if build_id < 1_000_000 {
        return Err("A valid Build ID (7+ digits) is required".to_string());
    }
    Ok(())
}

/// All published builds of a game, newest first (cached 24 h).
#[tauri::command]
pub async fn get_game_builds(app: AppHandle, app_id: u32) -> Result<Vec<BuildInfo>, String> {
    if app_id == 0 {
        return Err("A valid Steam App ID is required".to_string());
    }
    crate::desk_log_info!(
        "versioning",
        "Fetching build history for {}",
        crate::core::logger::format_appid(app_id)
    );
    build_service(&app)
        .list_builds(app_id)
        .await
        .map_err(String::from)
}

/// Applies a build: pins the Lua and reports the real outcome. Emits
/// `versioning://progress` along the way.
#[tauri::command]
pub async fn apply_game_version(
    app: AppHandle,
    app_id: u32,
    build_id: u64,
) -> Result<ApplyVersionReport, String> {
    use crate::application::acquisition::{global_registry, AcquisitionKind, AcquisitionPhase};

    let steam_path = command_steam_path(&app)?;
    validate_app_build(app_id, build_id)?;

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::VersionAuto,
        None,
        format!("Starting build {build_id} switch..."),
        Some(app.clone()),
    )?;
    let cancel = job.cancel_token();
    let started = Instant::now();
    crate::desk_log_info!(
        "versioning",
        "Apply start app_id={} build_id={} steam_path='{}'",
        app_id,
        build_id,
        steam_path
    );

    let result = async {
        job.transition_with_progress(
            AcquisitionPhase::ResolvingSource,
            5,
            "Resolving build manifests...",
        )?;
        let _ = app.emit(
            PROGRESS_EVENT,
            VersionProgressEvent {
                app_id,
                build_id,
                step: 5,
                message: "Resolving build manifests...".to_string(),
            },
        );

        let lua = LuaManifestPins::new(steam_path.clone(), app_id);
        let depot_ids = lua.depot_ids_from_file().map_err(|err| {
            if !lua.path_exists() {
                crate::versioning::error::VersionError::LuaMissing(
                    lua.lua_path().display().to_string(),
                )
                .to_string()
            } else {
                crate::versioning::error::VersionError::Lua(err).to_string()
            }
        })?;
        crate::desk_log_info!(
            "versioning",
            "Build snapshot input resolved app_id={} build_id={} depot_count={}",
            app_id,
            build_id,
            depot_ids.len()
        );

        cancel.check()?;
        let service = build_service(&app);
        let pins = match service
            .resolve_snapshot_pins(app_id, build_id, &depot_ids)
            .await
        {
            Ok(pins) => {
                crate::desk_log_info!(
                    "versioning",
                    "Build snapshot pins resolved app_id={} build_id={} pin_count={}",
                    app_id,
                    build_id,
                    pins.len()
                );
                pins
            }
            Err(err) => {
                crate::desk_log_error!(
                    "versioning",
                    "Apply of build {} for {} failed during pin resolution: {}",
                    build_id,
                    crate::core::logger::format_appid(app_id),
                    err
                );
                return Err(err.into());
            }
        };

        job.transition_with_progress(
            AcquisitionPhase::CompletingManifests,
            20,
            "Checking and fetching missing manifests...",
        )?;
        let hubcap_key = crate::core::settings::load_settings(&app)
            .hubcap_api_key
            .trim()
            .to_string();
        let generation = if hubcap_key.is_empty() {
            crate::manifest::resolver::Generation::PublicMirrorOnly
        } else {
            let _ = app.emit(
                PROGRESS_EVENT,
                VersionProgressEvent {
                    app_id,
                    build_id,
                    step: 20,
                    message: "Resolving missing manifests...".to_string(),
                },
            );
            crate::manifest::resolver::Generation::SettingsKey(hubcap_key.clone())
        };
        let resolution = crate::manifest::resolver::resolve_cancellable(
            crate::manifest::resolver::ManifestRequest {
                steam_path: steam_path.clone(),
                app_id,
                pins: pins.clone(),
                generation,
            },
            Some(&cancel),
        )
        .await?;
        if !resolution.is_complete() {
            let missing = crate::manifest::resolver::missing_labels(&resolution.missing).join(", ");
            if hubcap_key.is_empty() {
                return Err(format!(
                    "This version needs manifest(s) that are not stored locally: {missing}. Configure and validate a Hubcap API key before switching versions; no unauthenticated request-code fallback is used."
                ));
            }
            return Err(format!(
                "Could not resolve manifest(s) for build {build_id}: {missing}."
            ));
        }
        let generated_manifests = resolution.generated;

        job.transition(
            AcquisitionPhase::PreparingCommit,
            "Preparing atomic Steam commit...",
        )?;
        let plan = crate::core::game_mutations::MutationPlan::prepare(
            std::path::Path::new(&steam_path),
            app_id,
            "apply-version",
        )?;

        job.transition(
            AcquisitionPhase::Committing,
            "Installing build manifests and Lua...",
        )?;
        let mutation = plan.commit_for(&app).await?;
        let pins_for_apply = pins;
        let generated_for_apply = generated_manifests;
        let handle = app.clone();
        let pipeline_result = tauri::async_runtime::spawn_blocking(move || {
            let _mutation = mutation;
            let progress = |step: u8, message: &str| {
                let _ = handle.emit(
                    PROGRESS_EVENT,
                    VersionProgressEvent {
                        app_id,
                        build_id,
                        step,
                        message: message.to_string(),
                    },
                );
            };
            service.apply_build_sync(
                app_id,
                build_id,
                &steam_path,
                &pins_for_apply,
                &generated_for_apply,
                &progress,
            )
        })
        .await
        .map_err(|e| format!("Version task failed: {e}"))?;

        match pipeline_result {
            Ok(report) => {
                job.transition(
                    AcquisitionPhase::PostCommit,
                    "Refreshing library state...",
                )?;
                crate::desk_log_info!(
                    "versioning",
                    "Apply complete app_id={} build_id={} applied_pins={} manifests_found={} manifests_missing={} elapsed_ms={}",
                    app_id,
                    build_id,
                    report.applied_pins,
                    report.manifests_found,
                    report.manifests_missing.len(),
                    started.elapsed().as_millis()
                );
                crate::core::library_events::notify_lua_changed(
                    &app,
                    crate::core::library_events::LibraryChangeOrigin::Versioning,
                    [app_id],
                );
                Ok(report)
            }
            Err(err) => {
                crate::desk_log_error!(
                    "versioning",
                    "Apply of build {} for {} failed: {}",
                    build_id,
                    crate::core::logger::format_appid(app_id),
                    err
                );
                Err(err.into())
            }
        }
    }
    .await;

    job.finish(result, format!("Build {build_id} applied."))
}

/// Builds the user bookmarked for this game.
#[tauri::command]
pub fn get_saved_builds(app: AppHandle, app_id: u32) -> Result<Vec<SavedBuild>, String> {
    Ok(build_service(&app).list_saved(app_id))
}

#[tauri::command]
pub fn save_build(
    app: AppHandle,
    app_id: u32,
    build_id: u64,
    date: String,
    title: String,
) -> Result<SavedBuild, String> {
    validate_app_build(app_id, build_id)?;
    crate::desk_log_info!(
        "versioning",
        "Saving build {} for {}",
        build_id,
        crate::core::logger::format_appid(app_id)
    );
    build_service(&app)
        .save_build(app_id, build_id, date, title)
        .map_err(String::from)
}

#[tauri::command]
pub fn remove_saved_build(app: AppHandle, app_id: u32, build_id: u64) -> Result<(), String> {
    validate_app_build(app_id, build_id)?;
    build_service(&app)
        .remove_saved(app_id, build_id)
        .map_err(String::from)
}
