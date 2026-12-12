//! Latest-version provider download use cases.
//!
//! Every provider flows through the explicit acquisition state machine:
//! `AcquiringLock -> ResolvingSource -> DownloadingPackage -> CompletingManifests
//! -> PreparingCommit -> Committing -> PostCommit -> Completed`.

use super::concurrency::{acquire_latest_package, acquire_server_job, ServerJobGuard};
use super::installation::install_standard_package;
use super::model::{AuthenticatedDownloadRequest, LuaToolsDownloadRequest};
use super::package_completion::{
    complete_hubcap_package, complete_third_party_package, download_complete_luatools_package,
};
use super::validation::{validate_authenticated_download, validate_steam_download_path};
use crate::application::acquisition::{
    global_registry, AcquisitionJob, AcquisitionKind, AcquisitionPhase, AcquisitionProvider,
};
use crate::manifest::package::ManifestPackage;
use crate::providers::depotbox::DepotBoxClient;
use crate::providers::hubcap::HubcapClient;
use crate::providers::ryuu::RyuuClient;

pub async fn trigger_hubcap_download(
    app: &tauri::AppHandle,
    request: AuthenticatedDownloadRequest,
) -> Result<String, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    let api_key = request.api_key;
    if let Err(error) =
        validate_authenticated_download(&api_key, &steam_path, "call Hubcap Manifest")
    {
        crate::desk_log_error!(
            "store",
            "Download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        );
        return Err(error);
    }

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreLatest,
        Some(AcquisitionProvider::Hubcap),
        "Starting Hubcap download...",
        Some(app.clone()),
    )?;
    let _package_guard = acquire_latest_package(app_id).await?;
    crate::desk_log_info!(
        "store",
        "Triggering download for {} (source: hubcap)",
        crate::core::logger::format_appid(app_id)
    );

    let result = async {
        job.transition(
            AcquisitionPhase::ResolvingSource,
            "Validating Hubcap API key...",
        )?;
        let hubcap = HubcapClient::new(&api_key);
        if !hubcap.validate_api_key().await? {
            return Err(
                "Hubcap API key is not valid or is not allowed to make requests.".to_string(),
            );
        }
        job.transition(
            AcquisitionPhase::DownloadingPackage,
            "Downloading package from Hubcap...",
        )?;
        let mut package = hubcap.download_lua_package(app_id).await?;
        job.transition(
            AcquisitionPhase::CompletingManifests,
            "Checking and completing manifests...",
        )?;
        let cancel = job.cancel_token();
        complete_hubcap_package(app_id, &steam_path, &mut package, &api_key, &cancel).await?;
        install_standard_package(app, app_id, &steam_path, package, "Hubcap", &mut job).await
    }
    .await;

    let result = job.finish(result, "Hubcap download completed.");
    match &result {
        Ok(message) => crate::desk_log_info!(
            "store",
            "Successfully completed download for {}: {}",
            crate::core::logger::format_appid(app_id),
            message
        ),
        Err(error) => crate::desk_log_error!(
            "store",
            "Download failed for {} (source: hubcap): {}",
            crate::core::logger::format_appid(app_id),
            error
        ),
    }
    result
}

pub async fn trigger_ryuu_download(
    app: &tauri::AppHandle,
    request: AuthenticatedDownloadRequest,
) -> Result<String, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    let api_key = request.api_key;
    if let Err(error) = validate_authenticated_download(&api_key, &steam_path, "call Ryuu") {
        crate::desk_log_error!(
            "store",
            "Ryuu download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        );
        return Err(error);
    }

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreLatest,
        Some(AcquisitionProvider::Ryuu),
        "Starting Ryuu download...",
        Some(app.clone()),
    )?;
    let _package_guard = acquire_latest_package(app_id).await?;
    crate::desk_log_info!(
        "store",
        "Triggering Ryuu download for {}",
        crate::core::logger::format_appid(app_id)
    );

    let result = async {
        job.transition(
            AcquisitionPhase::DownloadingPackage,
            "Downloading package from Ryuu...",
        )?;
        let mut package = RyuuClient::new(api_key)
            .download_lua_package(app_id)
            .await?;
        job.transition(
            AcquisitionPhase::CompletingManifests,
            "Checking and completing manifests...",
        )?;
        let cancel = job.cancel_token();
        complete_third_party_package(app, app_id, &steam_path, &mut package, "Ryuu", &cancel)
            .await?;
        install_standard_package(app, app_id, &steam_path, package, "Ryuu", &mut job).await
    }
    .await;

    let result = job.finish(result, "Ryuu download completed.");
    match &result {
        Ok(message) => crate::desk_log_info!(
            "store",
            "Successfully completed Ryuu download for {}: {}",
            crate::core::logger::format_appid(app_id),
            message
        ),
        Err(error) => crate::desk_log_error!(
            "store",
            "Ryuu download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        ),
    }
    result
}

/// Starts one DepotBox job and returns the package together with the per-AppID
/// guard. The guard is the caller's to hold until publication finishes, so two
/// downloads of the same game can never interleave; the process-wide provider
/// lane is released as soon as the server owns the build.
pub(super) async fn acquire_depotbox_package(
    app_id: u32,
    api_key: &str,
    job: &mut AcquisitionJob,
) -> Result<(ServerJobGuard, ManifestPackage), String> {
    let cancel = job.cancel_token();
    let client = DepotBoxClient::new(api_key);
    let mut job_gate = acquire_server_job(app_id).await?;
    job.transition(
        AcquisitionPhase::ResolvingSource,
        "Queueing DepotBox package build...",
    )?;
    let remote_job = client.start_job(app_id).await?;
    job_gate.release_provider_lane();
    job.transition(
        AcquisitionPhase::DownloadingPackage,
        "Waiting for DepotBox server build...",
    )?;
    let package = client
        .wait_for_package_cancellable(&remote_job, Some(&cancel), |msg| {
            job.update_progress(42, format!("DepotBox: {msg}"));
        })
        .await?;
    Ok((job_gate, package))
}

pub async fn trigger_depotbox_download(
    app: &tauri::AppHandle,
    request: AuthenticatedDownloadRequest,
) -> Result<String, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    let api_key = request.api_key;
    if let Err(error) = validate_authenticated_download(&api_key, &steam_path, "call DepotBox") {
        crate::desk_log_error!(
            "store",
            "DepotBox download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        );
        return Err(error);
    }

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreLatest,
        Some(AcquisitionProvider::DepotBox),
        "Starting DepotBox download...",
        Some(app.clone()),
    )?;
    crate::desk_log_info!(
        "store",
        "Triggering DepotBox download for {} (source: depotbox)",
        crate::core::logger::format_appid(app_id)
    );

    let result = async {
        let (_job_guard, mut package) =
            acquire_depotbox_package(app_id, &api_key, &mut job).await?;
        job.transition(
            AcquisitionPhase::CompletingManifests,
            "Checking and completing manifests...",
        )?;
        let cancel = job.cancel_token();
        complete_third_party_package(app, app_id, &steam_path, &mut package, "DepotBox", &cancel)
            .await?;
        install_standard_package(app, app_id, &steam_path, package, "DepotBox", &mut job).await
    }
    .await;

    let result = job.finish(result, "DepotBox download completed.");
    match &result {
        Ok(message) => crate::desk_log_info!(
            "store",
            "Successfully completed DepotBox download for {}: {}",
            crate::core::logger::format_appid(app_id),
            message
        ),
        Err(error) => crate::desk_log_error!(
            "store",
            "DepotBox download failed for {} (source: depotbox): {}",
            crate::core::logger::format_appid(app_id),
            error
        ),
    }
    result
}

pub async fn trigger_luatools_download(
    app: &tauri::AppHandle,
    request: LuaToolsDownloadRequest,
) -> Result<String, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    validate_steam_download_path(&steam_path)?;

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreLatest,
        Some(AcquisitionProvider::LuaTools),
        "Starting LuaTools download...",
        Some(app.clone()),
    )?;
    let _package_guard = acquire_latest_package(app_id).await?;
    crate::desk_log_info!(
        "store",
        "Triggering authenticated LuaTools download for {}",
        crate::core::logger::format_appid(app_id)
    );

    let result = async {
        let package = download_complete_luatools_package(
            app,
            app_id,
            &steam_path,
            request.game_name.as_deref(),
            &mut job,
        )
        .await?;
        install_standard_package(app, app_id, &steam_path, package, "LuaTools", &mut job).await
    }
    .await;

    let result = job.finish(result, "LuaTools download completed.");
    match &result {
        Ok(message) => crate::desk_log_info!(
            "store",
            "LuaTools download completed for {}: {}",
            crate::core::logger::format_appid(app_id),
            message
        ),
        Err(error) => crate::desk_log_error!(
            "store",
            "LuaTools download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        ),
    }
    result
}
