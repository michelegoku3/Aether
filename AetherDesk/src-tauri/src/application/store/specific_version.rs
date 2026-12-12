//! Specific-version provider download use cases.
//!
//! Every provider flows through the explicit acquisition state machine and
//! shared atomic installer. Hubcap keeps its residual-download policy: unlike
//! Ryuu, DepotBox, and LuaTools, it does not clear partial Steam downloads
//! before publishing.

use super::concurrency::acquire_latest_package;
use super::installation::{install_specific_package, SpecificInstallPolicy};
use super::latest_download::acquire_depotbox_package;
use super::model::{AuthenticatedDownloadRequest, LuaToolsDownloadRequest};
use super::package_completion::{
    complete_specific_package, complete_third_party_package, download_complete_luatools_package,
};
use super::validation::{validate_authenticated_download, validate_steam_download_path};
use crate::application::acquisition::{
    global_registry, AcquisitionKind, AcquisitionPhase, AcquisitionProvider,
};
use crate::manifest::pins::{LuaManifestPins, LuaManifestRow};
use crate::providers::hubcap::HubcapClient;
use crate::providers::ryuu::RyuuClient;

pub async fn prepare_specific_version_download(
    app: &tauri::AppHandle,
    request: AuthenticatedDownloadRequest,
) -> Result<Vec<LuaManifestRow>, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    let api_key = request.api_key;
    if let Err(error) =
        validate_authenticated_download(&api_key, &steam_path, "download the Lua file")
    {
        crate::desk_log_error!(
            "store",
            "Specific version download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        );
        return Err(error);
    }

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreSpecific,
        Some(AcquisitionProvider::Hubcap),
        "Starting Hubcap specific version download...",
        Some(app.clone()),
    )?;
    let _package_guard = acquire_latest_package(app_id).await?;
    crate::desk_log_info!(
        "store",
        "Preparing specific version download for {} (source: hubcap)",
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
        let manifest_rows = LuaManifestPins::rows_from_content(&package.lua_content);
        if manifest_rows.is_empty() {
            return Err("The downloaded Lua does not contain any setManifestid entries, so it was not installed. Try another source or verify the provider returned the full Lua with manifests.".to_string());
        }

        job.transition(
            AcquisitionPhase::CompletingManifests,
            "Checking and completing manifests...",
        )?;
        let cancel = job.cancel_token();
        complete_specific_package(app_id, &steam_path, &mut package, &api_key, &cancel).await?;
        install_specific_package(
            app,
            app_id,
            &steam_path,
            package,
            "Hubcap",
            SpecificInstallPolicy {
                clear_residual_download: false,
            },
            &mut job,
        )
        .await
    }
    .await;

    let result = job.finish(result, "Specific version Lua ready.");
    match &result {
        Ok(rows) => crate::desk_log_info!(
            "store",
            "Successfully prepared specific version download for {}: {} row(s) installed",
            crate::core::logger::format_appid(app_id),
            rows.len()
        ),
        Err(error) => crate::desk_log_error!(
            "store",
            "Specific version download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        ),
    }
    result
}

pub async fn prepare_ryuu_specific_version_download(
    app: &tauri::AppHandle,
    request: AuthenticatedDownloadRequest,
) -> Result<Vec<LuaManifestRow>, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    let api_key = request.api_key;
    validate_authenticated_download(&api_key, &steam_path, "download the Lua file from Ryuu")?;

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreSpecific,
        Some(AcquisitionProvider::Ryuu),
        "Starting Ryuu specific version download...",
        Some(app.clone()),
    )?;
    let _package_guard = acquire_latest_package(app_id).await?;
    crate::desk_log_info!(
        "store",
        "Preparing Ryuu specific version download for {}",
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
        install_specific_package(
            app,
            app_id,
            &steam_path,
            package,
            "Ryuu",
            SpecificInstallPolicy::default(),
            &mut job,
        )
        .await
    }
    .await;

    let result = job.finish(result, "Specific version Lua ready.");
    if let Ok(installed_rows) = &result {
        crate::desk_log_info!(
            "store",
            "Successfully prepared Ryuu specific version download for {}: {} row(s) installed",
            crate::core::logger::format_appid(app_id),
            installed_rows.len()
        );
    }
    result
}

pub async fn prepare_depotbox_specific_version_download(
    app: &tauri::AppHandle,
    request: AuthenticatedDownloadRequest,
) -> Result<Vec<LuaManifestRow>, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    let api_key = request.api_key;
    if let Err(error) = validate_authenticated_download(
        &api_key,
        &steam_path,
        "download the Lua file from DepotBox",
    ) {
        crate::desk_log_error!(
            "store",
            "DepotBox specific version download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        );
        return Err(error);
    }

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreSpecific,
        Some(AcquisitionProvider::DepotBox),
        "Starting DepotBox specific version download...",
        Some(app.clone()),
    )?;
    crate::desk_log_info!(
        "store",
        "Preparing DepotBox specific version download for {}",
        crate::core::logger::format_appid(app_id)
    );

    let result = async {
        let (_job_guard, mut package) = acquire_depotbox_package(app_id, &api_key, &mut job).await?;
        let manifest_rows = LuaManifestPins::rows_from_content(&package.lua_content);
        if manifest_rows.is_empty() {
            return Err("The downloaded Lua from DepotBox does not contain any setManifestid entries, so it was not installed. Try another source or verify the provider returned the full Lua with manifests.".to_string());
        }
        job.transition(
            AcquisitionPhase::CompletingManifests,
            "Checking and completing manifests...",
        )?;
        let cancel = job.cancel_token();
        complete_third_party_package(app, app_id, &steam_path, &mut package, "DepotBox", &cancel)
            .await?;
        install_specific_package(
            app,
            app_id,
            &steam_path,
            package,
            "DepotBox",
            SpecificInstallPolicy::default(),
            &mut job,
        )
        .await
    }
    .await;

    let result = job.finish(result, "Specific version Lua ready.");
    match &result {
        Ok(rows) => crate::desk_log_info!(
            "store",
            "Successfully prepared DepotBox specific version download for {}: {} row(s) installed",
            crate::core::logger::format_appid(app_id),
            rows.len()
        ),
        Err(error) => crate::desk_log_error!(
            "store",
            "DepotBox specific version download failed for {}: {}",
            crate::core::logger::format_appid(app_id),
            error
        ),
    }
    result
}

pub async fn prepare_luatools_specific_version_download(
    app: &tauri::AppHandle,
    request: LuaToolsDownloadRequest,
) -> Result<Vec<LuaManifestRow>, String> {
    let app_id = request.download.app_id;
    let steam_path = request.download.steam_path;
    validate_steam_download_path(&steam_path)?;

    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::StoreSpecific,
        Some(AcquisitionProvider::LuaTools),
        "Starting LuaTools specific version download...",
        Some(app.clone()),
    )?;
    let _package_guard = acquire_latest_package(app_id).await?;
    crate::desk_log_info!(
        "store",
        "Preparing LuaTools specific-version download for {}",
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
        install_specific_package(
            app,
            app_id,
            &steam_path,
            package,
            "LuaTools",
            SpecificInstallPolicy::default(),
            &mut job,
        )
        .await
    }
    .await;

    job.finish(result, "Specific version Lua ready.")
}
