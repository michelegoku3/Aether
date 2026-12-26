//! Tauri IPC commands for ADD DLCs (AetherDLL `.lua` + SmokeAPI/CreamAPI).

use super::command_steam_path;
use crate::core::settings::load_settings;
use crate::dlc::acquire::{
    acquire_dlcs_via_bundle, acquire_dlcs_via_luatools_single, apply_entitlement_dlcs,
    remove_dlc_from_lua, toggle_dlc_in_lua, DlcApplyMode, DlcApplyOutcome, DlcBundleSource,
    DlcMutationOutcome,
};
use crate::dlc::catalog::{discover_game_dlcs, resolve_dlc_depot_map, DlcCatalogEntry};
use crate::dlc::unlockers::{
    inspect_unlocker_status, install_unlocker, uninstall_unlocker, DlcUnlockerKind,
    DlcUnlockerOutcome, DlcUnlockerStatus,
};
use crate::providers::luatools::{LuaToolsClient, LuaToolsDlcInfo};
use crate::steam::library::{SteamDlcTargetGame, SteamLibraryScanner};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameDlcCatalogResponse {
    pub base_app_id: u32,
    pub base_name: String,
    pub has_lua: bool,
    pub is_dlc_only_lua: bool,
    pub installed: bool,
    pub game_path: String,
    pub dlcs: Vec<DlcCatalogEntry>,
    pub unlocker_status: DlcUnlockerStatus,
}

fn find_target_game(steam_root: &std::path::Path, app_id: u32) -> Option<SteamDlcTargetGame> {
    SteamLibraryScanner::new(steam_root)
        .scan_all_dlc_targets()
        .into_iter()
        .find(|g| g.id == app_id)
}

#[tauri::command]
pub async fn list_dlc_target_games(
    app: tauri::AppHandle,
) -> Result<Vec<SteamDlcTargetGame>, String> {
    let settings = load_settings(&app);
    let steam_root = match crate::steam::resolve::resolve_steam_path(&settings.steam_path) {
        Ok(root) => root,
        Err(crate::steam::resolve::SteamPathError::Empty) => return Ok(Vec::new()),
        Err(error) => return Err(error.message(&settings.steam_path)),
    };
    let scanner = SteamLibraryScanner::new(steam_root);
    tauri::async_runtime::spawn_blocking(move || scanner.scan_all_dlc_targets())
        .await
        .map_err(|e| format!("Failed to scan Steam games: {e}"))
}

#[tauri::command]
pub async fn get_game_dlcs(
    app: tauri::AppHandle,
    app_id: u32,
    force_refresh: Option<bool>,
) -> Result<GameDlcCatalogResponse, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let target = {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || find_target_game(&root, app_id))
            .await
            .map_err(|e| format!("Failed to inspect local Steam game: {e}"))?
    };

    let library_path = target
        .as_ref()
        .filter(|t| !t.library_path.is_empty())
        .map(|t| PathBuf::from(&t.library_path));
    let game_path_buf = target
        .as_ref()
        .filter(|t| !t.game_path.is_empty())
        .map(|t| PathBuf::from(&t.game_path));
    let fallback_name = target
        .as_ref()
        .map(|t| t.name.clone())
        .unwrap_or_else(|| format!("App {app_id}"));

    let discovered = discover_game_dlcs(
        &steam_root,
        library_path.as_deref(),
        app_id,
        &fallback_name,
        force_refresh.unwrap_or(false),
    )
    .await?;

    let unlocker_status = {
        let gp = game_path_buf.clone();
        tauri::async_runtime::spawn_blocking(move || inspect_unlocker_status(gp.as_deref()))
            .await
            .map_err(|e| format!("Failed to inspect DLL unlocker status: {e}"))?
    };

    Ok(GameDlcCatalogResponse {
        base_app_id: discovered.base_app_id,
        base_name: discovered.base_name,
        has_lua: discovered.has_lua,
        is_dlc_only_lua: discovered.is_dlc_only_lua,
        installed: target.as_ref().is_some_and(|t| t.installed),
        game_path: target.map(|t| t.game_path).unwrap_or_default(),
        dlcs: discovered.entries,
        unlocker_status,
    })
}

#[tauri::command]
pub async fn apply_lua_dlcs(
    app: tauri::AppHandle,
    app_id: u32,
    dlc_ids: Vec<u32>,
    mode: DlcApplyMode,
    source: Option<DlcBundleSource>,
) -> Result<DlcApplyOutcome, String> {
    if dlc_ids.is_empty() {
        return Err("Select at least one DLC first.".into());
    }
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(&root, app_id, None)
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))??;
    }
    let settings = load_settings(&app);

    let (steamcmd, dlc_depot_map) = resolve_dlc_depot_map(app_id, &dlc_ids).await;
    crate::desk_log_info!(
        "dlc",
        "Apply DLCs: app={} mode={:?} source={:?} dlc_ids={:?} resolved_depots={:?}",
        app_id,
        mode,
        source,
        dlc_ids,
        dlc_depot_map
    );

    let target = {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || find_target_game(&root, app_id))
            .await
            .ok()
            .flatten()
    };
    let base_name = target
        .as_ref()
        .map(|t| t.name.clone())
        .or_else(|| steamcmd.as_ref().and_then(|s| s.name.clone()))
        .unwrap_or_else(|| format!("App {app_id}"));

    let metas =
        crate::steam::store_items::fetch_store_items_for_country(dlc_ids.clone(), "US").await;
    let dlc_names: HashMap<u32, String> = metas
        .into_iter()
        .filter_map(|(id, m)| m.name.map(|n| (id, n)))
        .collect();

    match mode {
        DlcApplyMode::Entitlement => {
            let pairs: Vec<(u32, Option<String>)> = dlc_ids
                .iter()
                .map(|&id| (id, dlc_names.get(&id).cloned()))
                .collect();
            apply_entitlement_dlcs(&steam_root, app_id, &pairs).await
        }
        DlcApplyMode::LuaToolsSingle => {
            acquire_dlcs_via_luatools_single(
                &steam_root,
                app_id,
                &base_name,
                &dlc_ids,
                &dlc_depot_map,
                &dlc_names,
            )
            .await
        }
        DlcApplyMode::BundleExtract => {
            let chosen = source.ok_or_else(|| "Select a bundle source first.".to_string())?;
            let api_key: Option<&str> = match chosen {
                DlcBundleSource::Hubcap => Some(settings.hubcap_api_key.as_str()),
                DlcBundleSource::Ryuu => Some(settings.ryuu_api_key.as_str()),
                DlcBundleSource::DepotBox => Some(settings.depotbox_api_key.as_str()),
                DlcBundleSource::LuaTools => None,
            };
            acquire_dlcs_via_bundle(
                &steam_root,
                app_id,
                &base_name,
                chosen,
                api_key,
                &dlc_ids,
                &dlc_depot_map,
                &dlc_names,
            )
            .await
        }
    }
}

#[tauri::command]
pub async fn toggle_lua_dlc(
    app: tauri::AppHandle,
    app_id: u32,
    dlc_id: u32,
    enabled: bool,
) -> Result<DlcMutationOutcome, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(&root, app_id, None)
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))??;
    }
    let (_, mut depot_map) = resolve_dlc_depot_map(app_id, &[dlc_id]).await;
    let exclusive_depots = depot_map.remove(&dlc_id).unwrap_or_default();
    crate::desk_log_info!(
        "dlc",
        "Toggle DLC: app={} dlc={} enabled={} exclusive_depots={:?}",
        app_id,
        dlc_id,
        enabled,
        exclusive_depots
    );
    toggle_dlc_in_lua(&steam_root, app_id, dlc_id, &exclusive_depots, enabled).await
}

#[tauri::command]
pub async fn remove_lua_dlc(
    app: tauri::AppHandle,
    app_id: u32,
    dlc_id: u32,
) -> Result<DlcMutationOutcome, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(&root, app_id, None)
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))??;
    }
    let (_, mut depot_map) = resolve_dlc_depot_map(app_id, &[dlc_id]).await;
    let exclusive_depots = depot_map.remove(&dlc_id).unwrap_or_default();
    crate::desk_log_info!(
        "dlc",
        "Remove DLC: app={} dlc={} exclusive_depots={:?}",
        app_id,
        dlc_id,
        exclusive_depots
    );
    remove_dlc_from_lua(&steam_root, app_id, dlc_id, &exclusive_depots).await
}

#[tauri::command]
pub async fn probe_luatools_dlc(app_id: u32, dlc_id: u32) -> Result<LuaToolsDlcInfo, String> {
    LuaToolsClient::new().fetch_dlc_info(dlc_id, app_id).await
}

#[tauri::command]
pub async fn install_dlc_unlocker(
    app: tauri::AppHandle,
    app_id: u32,
    kind: DlcUnlockerKind,
    dlc_ids: Vec<u32>,
    unlock_all: bool,
) -> Result<DlcUnlockerOutcome, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let target = {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || find_target_game(&root, app_id))
            .await
            .map_err(|e| format!("Failed to locate game folder: {e}"))?
    }
    .ok_or_else(|| format!("Game {app_id} is not installed in Steam."))?;

    if !target.installed || target.game_path.is_empty() {
        return Err("DLL unlockers require the game to be installed locally.".into());
    }
    {
        let root = steam_root.clone();
        let name = target.name.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(&root, app_id, Some(&name))
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))??;
    }

    let metas =
        crate::steam::store_items::fetch_store_items_for_country(dlc_ids.clone(), "US").await;
    let dlcs: Vec<(u32, String)> = dlc_ids
        .into_iter()
        .filter(|&id| id > 0 && id != app_id)
        .map(|id| {
            let name = metas
                .get(&id)
                .and_then(|m| m.name.clone())
                .unwrap_or_else(|| format!("DLC_{id}"));
            (id, name)
        })
        .collect();

    let game_dir = PathBuf::from(&target.game_path);
    install_unlocker(&steam_root, &game_dir, app_id, kind, &dlcs, unlock_all).await
}

#[tauri::command]
pub async fn uninstall_dlc_unlocker(
    app: tauri::AppHandle,
    app_id: u32,
) -> Result<DlcUnlockerOutcome, String> {
    let steam_root = PathBuf::from(command_steam_path(&app)?);
    let target = {
        let root = steam_root.clone();
        tauri::async_runtime::spawn_blocking(move || find_target_game(&root, app_id))
            .await
            .map_err(|e| format!("Failed to locate game folder: {e}"))?
    }
    .ok_or_else(|| format!("Game {app_id} is not installed in Steam."))?;

    if target.game_path.is_empty() {
        return Err("Game installation folder could not be resolved.".into());
    }
    {
        let root = steam_root.clone();
        let name = target.name.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(&root, app_id, Some(&name))
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))??;
    }

    let game_dir = PathBuf::from(&target.game_path);
    uninstall_unlocker(&steam_root, &game_dir, app_id).await
}
