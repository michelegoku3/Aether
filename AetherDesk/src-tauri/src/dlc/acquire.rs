//! Atomic Lua DLC mutations (entitlement add, LuaTools single-DLC generate,
//! base-bundle DLC extraction, reversible toggle, and clean removal).
//!
//! All network calls run *before* acquiring `core::game_mutations::acquire`.
//! Disk writes re-read `<base_app_id>.lua` under the per-AppID lock, back up
//! the prior file, and write atomically while preserving the owned-base-game
//! DLC-only invariant.

use crate::core::backup::GameBackup;
use crate::core::game_mutations;
use crate::dlc::catalog::local_manifest_exists;
use crate::dlc::lua_doc::{
    extract_dlc_entries_from_bundle, inspect_dlc_lua, merge_dlc_entries, remove_dlc_entries,
    set_dlc_enabled, DlcLuaEntry,
};
use crate::manifest::identity::verify_manifest_bytes;
use crate::manifest::package::{ManifestPackage, ManifestPackageFile};
use crate::manifest::pins::DepotManifestPin;
use crate::manifest::resolver::manifest_file_name;
use crate::providers::depotbox::DepotBoxClient;
use crate::providers::hubcap::HubcapClient;
use crate::providers::luatools::{fetch_public_manifest, LuaToolsClient};
use crate::providers::ryuu::RyuuClient;
use crate::steam::compat::SteamCompat;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlcApplyMode {
    Entitlement,
    LuaToolsSingle,
    BundleExtract,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlcBundleSource {
    Hubcap,
    Ryuu,
    LuaTools,
    DepotBox,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlcApplyOutcome {
    pub added_dlcs: usize,
    pub added_depots: usize,
    pub staged_manifests: usize,
    pub missing_keys_dlcs: Vec<u32>,
    pub is_dlc_only_lua: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlcMutationOutcome {
    pub changed_lines: usize,
    pub deleted_empty_file: bool,
    pub message: String,
}

fn write_file_atomic(target: &Path, content: &str) -> Result<(), String> {
    crate::core::state_io::write_atomic(target, content.as_bytes())
}

fn parse_manifest_filename(file_name: &str) -> Option<(u32, String)> {
    let base = Path::new(file_name).file_name()?.to_str()?;
    crate::manifest::resolver::parse_manifest_filename(base)
}

fn stage_manifest_bytes(
    steam_root: &Path,
    backup: Option<&GameBackup>,
    depot_id: u32,
    gid: &str,
    bytes: &[u8],
) -> Result<bool, String> {
    let pin = DepotManifestPin {
        depot_id,
        manifest_id: gid.to_string(),
    };
    let gid_num = gid
        .parse::<u64>()
        .map_err(|_| format!("Invalid manifest GID '{gid}' for depot {depot_id}"))?;
    verify_manifest_bytes(bytes, depot_id, gid_num)
        .map_err(|e| format!("Manifest verification failed for {depot_id}_{gid}: {e}"))?;

    let depotcache = steam_root.join("depotcache");
    fs::create_dir_all(&depotcache)
        .map_err(|e| format!("Failed to create depotcache {}: {e}", depotcache.display()))?;
    let file_name = manifest_file_name(&pin);
    let dest = depotcache.join(&file_name);
    if !dest.is_file() {
        crate::core::state_io::write_atomic(&dest, bytes)?;
        if let Some(bk) = backup {
            bk.backup_manifest_bytes(&file_name, bytes);
        }
        return Ok(true);
    }
    Ok(false)
}

/// Commits entitlement-only DLCs (`addappid(<dlc_id>)`) atomically under the
/// per-AppID mutation lock.
pub async fn apply_entitlement_dlcs(
    steam_root: &Path,
    base_app_id: u32,
    dlcs: &[(u32, Option<String>)],
) -> Result<DlcApplyOutcome, String> {
    let entries: Vec<DlcLuaEntry> = dlcs
        .iter()
        .filter(|(id, _)| *id > 0 && *id != base_app_id)
        .map(|(id, name)| DlcLuaEntry {
            dlc_id: *id,
            name: name.clone(),
            depots: Vec::new(),
        })
        .collect();
    if entries.is_empty() {
        return Err("Select at least one DLC to add.".into());
    }
    commit_dlc_entries(
        steam_root,
        base_app_id,
        entries,
        Vec::new(),
        &HashMap::new(),
        false,
    )
    .await
}

/// Stages verified manifests for `entries` (optionally attempting public mirror
/// completion *before* taking the mutation lock), skips any depot DLC that lacks
/// a decryption key (neither provided nor already present on disk) so Steam
/// never enters a "Content still encrypted" loop, strips unverified pins, and
/// merges the committable entries atomically into `<base_app_id>.lua`.
pub async fn commit_dlc_entries(
    steam_root: &Path,
    base_app_id: u32,
    entries: Vec<DlcLuaEntry>,
    package_manifests: Vec<ManifestPackageFile>,
    expected_depot_dlcs: &HashMap<u32, Vec<u32>>,
    try_public_mirror: bool,
) -> Result<DlcApplyOutcome, String> {
    let allowed_depots: HashSet<u32> = entries
        .iter()
        .flat_map(|e| e.depots.iter())
        .filter(|d| d.decryption_key.is_some() && d.depot_id > 0 && d.depot_id != base_app_id)
        .map(|d| d.depot_id)
        .collect();

    // Index manifests shipped in the provider package.
    let mut bundled_bytes: HashMap<(u32, String), Vec<u8>> = HashMap::new();
    for file in package_manifests {
        if let Some((depot_id, gid)) = parse_manifest_filename(&file.file_name) {
            if allowed_depots.contains(&depot_id) {
                bundled_bytes.insert((depot_id, gid), file.bytes);
            }
        }
    }

    // Attempt public-mirror completion outside the mutation lock for any keyed
    // depot pin that is neither on disk nor inside the bundle.
    if try_public_mirror {
        for entry in &entries {
            for depot in &entry.depots {
                if depot.decryption_key.is_none() {
                    continue;
                }
                let Some(ref gid) = depot.manifest_gid else {
                    continue;
                };
                if local_manifest_exists(steam_root, depot.depot_id, gid)
                    || bundled_bytes.contains_key(&(depot.depot_id, gid.clone()))
                {
                    continue;
                }
                if let Ok(gid_num) = gid.parse::<u64>() {
                    if let Ok(Some(bytes)) = fetch_public_manifest(depot.depot_id, gid_num).await {
                        bundled_bytes.insert((depot.depot_id, gid.clone()), bytes);
                    }
                }
            }
        }
    }

    let _guard = game_mutations::acquire(steam_root, base_app_id, "dlc_apply").await?;
    let backup = GameBackup::for_app(base_app_id).ok();

    let compat = SteamCompat::new(&steam_root.to_string_lossy());
    let lua_path = compat.get_plugin_dir().join(format!("{base_app_id}.lua"));
    let existing = fs::read_to_string(&lua_path).unwrap_or_default();
    let prior_state = inspect_dlc_lua(&existing, base_app_id);
    let is_dlc_only = prior_state.is_dlc_only;

    // Never commit a depot DLC that lacks a decryption key both in the incoming
    // package and in the existing Lua: writing a bare `addappid(<dlc_id>)` for
    // an encrypted depot DLC causes Steam to fail with "Missing decryption key"
    // ("Content still encrypted").
    let mut committable_entries: Vec<DlcLuaEntry> = Vec::with_capacity(entries.len());
    let mut missing_keys_dlcs: Vec<u32> = Vec::new();
    for mut entry in entries {
        let expected = expected_depot_dlcs.get(&entry.dlc_id);
        let expects_depots = expected.is_some_and(|ds| !ds.is_empty()) || !entry.depots.is_empty();
        let has_incoming_key = entry.depots.iter().any(|d| d.decryption_key.is_some());
        let has_existing_key = expected
            .is_some_and(|ds| ds.iter().any(|d| prior_state.keyed_depots.contains_key(d)))
            || entry
                .depots
                .iter()
                .any(|d| prior_state.keyed_depots.contains_key(&d.depot_id));

        if expects_depots && !has_incoming_key && !has_existing_key {
            missing_keys_dlcs.push(entry.dlc_id);
            continue;
        }

        entry.depots.retain(|d| {
            d.decryption_key.is_some() || prior_state.keyed_depots.contains_key(&d.depot_id)
        });
        committable_entries.push(entry);
    }

    let format_id_list = |ids: &[u32]| -> String {
        ids.iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };

    if committable_entries.is_empty() {
        let skipped_ids = format_id_list(&missing_keys_dlcs);
        crate::desk_log_warn!(
            "dlc",
            "Commit DLCs: app={} skipped all {} depot DLC(s) without decryption keys (Lua untouched): {:?}",
            base_app_id,
            missing_keys_dlcs.len(),
            missing_keys_dlcs
        );
        let message = format!(
            "Skipped {} depot DLC(s) because the selected source had no decryption key(s) for them (App IDs: {}). Try another source.",
            missing_keys_dlcs.len(),
            skipped_ids
        );
        return Ok(DlcApplyOutcome {
            added_dlcs: 0,
            added_depots: 0,
            staged_manifests: 0,
            missing_keys_dlcs,
            is_dlc_only_lua: is_dlc_only,
            message,
        });
    }

    let committable_depots: HashSet<u32> = committable_entries
        .iter()
        .flat_map(|e| e.depots.iter().map(|d| d.depot_id))
        .collect();
    let mut staged_manifests = 0usize;
    let mut failed_manifests = 0usize;
    for ((depot_id, gid), bytes) in &bundled_bytes {
        if !committable_depots.contains(depot_id) {
            continue;
        }
        match stage_manifest_bytes(steam_root, backup.as_ref(), *depot_id, gid, bytes) {
            Ok(true) => staged_manifests += 1,
            Ok(false) => {}
            Err(err) => {
                failed_manifests += 1;
                crate::desk_log_warn!(
                    "dlc",
                    "Commit DLCs: app={} failed to stage manifest {}_{}.manifest: {}",
                    base_app_id,
                    depot_id,
                    gid,
                    err
                );
            }
        }
    }

    // Enforce invariant: never write `setManifestid` unless the manifest file
    // actually exists in `depotcache/`.
    let mut added_depots = 0usize;
    for entry in &mut committable_entries {
        for depot in &mut entry.depots {
            if depot.decryption_key.is_some() {
                added_depots += 1;
            }
            if let Some(ref gid) = depot.manifest_gid {
                if !local_manifest_exists(steam_root, depot.depot_id, gid) {
                    depot.manifest_gid = None;
                }
            }
        }
    }

    if !existing.is_empty() {
        if let Some(ref bk) = backup {
            let _ = bk.store_history_version(base_app_id, existing.as_bytes());
        }
    }

    let merged = merge_dlc_entries(&existing, base_app_id, is_dlc_only, &committable_entries);

    write_file_atomic(&lua_path, &merged)?;
    if let Some(ref bk) = backup {
        let _ = bk.store_history_version(base_app_id, merged.as_bytes());
    }

    let added_dlcs = committable_entries.len();
    let mut message = if staged_manifests > 0 {
        format!(
            "Added {added_dlcs} DLC(s) ({added_depots} depot key(s), {staged_manifests} manifest(s) staged)."
        )
    } else if added_depots > 0 {
        format!("Added {added_dlcs} DLC(s) ({added_depots} depot key(s)).")
    } else {
        format!("Added {added_dlcs} entitlement DLC(s) to {base_app_id}.lua.")
    };

    if failed_manifests > 0 {
        message.push_str(&format!(
            " Failed to stage {failed_manifests} manifest(s) (see log)."
        ));
    }

    if !missing_keys_dlcs.is_empty() {
        let skipped_ids = format_id_list(&missing_keys_dlcs);
        message.push_str(&format!(
            " Skipped {} DLC(s) missing decryption keys (App IDs: {skipped_ids}).",
            missing_keys_dlcs.len()
        ));
        crate::desk_log_warn!(
            "dlc",
            "Commit DLCs: app={} skipped {} depot DLC(s) without decryption keys: {:?}",
            base_app_id,
            missing_keys_dlcs.len(),
            missing_keys_dlcs
        );
    }
    crate::desk_log_info!(
        "dlc",
        "Commit DLCs: app={} added_dlcs={} skipped_missing_keys={} added_depots={} staged_manifests={} dlc_only={}",
        base_app_id,
        added_dlcs,
        missing_keys_dlcs.len(),
        added_depots,
        staged_manifests,
        is_dlc_only
    );

    Ok(DlcApplyOutcome {
        added_dlcs,
        added_depots,
        staged_manifests,
        missing_keys_dlcs,
        is_dlc_only_lua: is_dlc_only,
        message,
    })
}

/// Comments or uncomments one DLC (and its exclusive depots) in `<base_app_id>.lua`.
pub async fn toggle_dlc_in_lua(
    steam_root: &Path,
    base_app_id: u32,
    dlc_id: u32,
    exclusive_depots: &[u32],
    enabled: bool,
) -> Result<DlcMutationOutcome, String> {
    let _guard = game_mutations::acquire(steam_root, base_app_id, "dlc_toggle").await?;
    let compat = SteamCompat::new(&steam_root.to_string_lossy());
    let lua_path = compat.get_plugin_dir().join(format!("{base_app_id}.lua"));
    let existing = fs::read_to_string(&lua_path)
        .map_err(|_| format!("No Lua file found for App ID {base_app_id}."))?;

    if let Ok(bk) = GameBackup::for_app(base_app_id) {
        let _ = bk.store_history_version(base_app_id, existing.as_bytes());
    }

    let (updated, changed_lines) =
        set_dlc_enabled(&existing, base_app_id, dlc_id, exclusive_depots, enabled);
    if changed_lines == 0 {
        return Ok(DlcMutationOutcome {
            changed_lines: 0,
            deleted_empty_file: false,
            message: format!("DLC {dlc_id} was already in the requested state."),
        });
    }

    write_file_atomic(&lua_path, &updated)?;
    let verb = if enabled { "Enabled" } else { "Disabled" };
    Ok(DlcMutationOutcome {
        changed_lines,
        deleted_empty_file: false,
        message: format!("{verb} DLC {dlc_id} in {base_app_id}.lua."),
    })
}

/// Removes one DLC (and its exclusive depots) from `<base_app_id>.lua`.
/// If the file was DLC-only (owned base game) and becomes empty, deletes the
/// file cleanly so no phantom entry remains in Library.
pub async fn remove_dlc_from_lua(
    steam_root: &Path,
    base_app_id: u32,
    dlc_id: u32,
    exclusive_depots: &[u32],
) -> Result<DlcMutationOutcome, String> {
    let _guard = game_mutations::acquire(steam_root, base_app_id, "dlc_remove").await?;
    let compat = SteamCompat::new(&steam_root.to_string_lossy());
    let lua_path = compat.get_plugin_dir().join(format!("{base_app_id}.lua"));
    let existing = fs::read_to_string(&lua_path)
        .map_err(|_| format!("No Lua file found for App ID {base_app_id}."))?;

    if let Ok(bk) = GameBackup::for_app(base_app_id) {
        let _ = bk.store_history_version(base_app_id, existing.as_bytes());
    }

    let res = remove_dlc_entries(&existing, base_app_id, dlc_id, exclusive_depots);
    if res.removed_lines == 0 {
        return Ok(DlcMutationOutcome {
            changed_lines: 0,
            deleted_empty_file: false,
            message: format!("DLC {dlc_id} was not present in {base_app_id}.lua."),
        });
    }

    if res.is_empty_dlc_only {
        fs::remove_file(&lua_path)
            .map_err(|e| format!("Failed to delete empty DLC-only Lua: {e}"))?;
        return Ok(DlcMutationOutcome {
            changed_lines: res.removed_lines,
            deleted_empty_file: true,
            message: format!(
                "Removed DLC {dlc_id} and cleaned up empty DLC-only file {base_app_id}.lua."
            ),
        });
    }

    write_file_atomic(&lua_path, &res.content)?;
    Ok(DlcMutationOutcome {
        changed_lines: res.removed_lines,
        deleted_empty_file: false,
        message: format!("Removed DLC {dlc_id} from {base_app_id}.lua."),
    })
}

/// Downloads individual DLC packages via LuaTools `/api/dlc/generate` and
/// merges them into `<base_app_id>.lua`.
pub async fn acquire_dlcs_via_luatools_single(
    steam_root: &Path,
    base_app_id: u32,
    base_name: &str,
    dlc_ids: &[u32],
    dlc_depot_map: &HashMap<u32, Vec<u32>>,
    dlc_names: &HashMap<u32, String>,
) -> Result<DlcApplyOutcome, String> {
    if dlc_ids.is_empty() {
        return Err("Select at least one DLC to download.".into());
    }
    let client = LuaToolsClient::new();
    let mut all_entries: Vec<DlcLuaEntry> = Vec::new();
    let mut all_manifests: Vec<ManifestPackageFile> = Vec::new();

    for &dlc_id in dlc_ids {
        if dlc_id == 0 || dlc_id == base_app_id {
            continue;
        }
        let package = client
            .download_dlc_package(dlc_id, base_app_id, Some(base_name))
            .await?;
        let extracted = extract_dlc_entries_from_bundle(
            &package.lua_content,
            base_app_id,
            &[dlc_id],
            dlc_depot_map,
            dlc_names,
        );
        all_entries.extend(extracted);
        all_manifests.extend(package.manifest_files);
    }

    commit_dlc_entries(
        steam_root,
        base_app_id,
        all_entries,
        all_manifests,
        dlc_depot_map,
        true,
    )
    .await
}

async fn download_bundle_package(
    source: DlcBundleSource,
    api_key: Option<&str>,
    target_app_id: u32,
    display_name: &str,
) -> Result<ManifestPackage, String> {
    match source {
        DlcBundleSource::Hubcap => {
            let key = api_key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .ok_or_else(|| "Hubcap API key is required in Settings.".to_string())?;
            let hubcap = HubcapClient::new(key);
            hubcap.download_lua_package(target_app_id).await
        }
        DlcBundleSource::Ryuu => {
            let key = api_key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .ok_or_else(|| "Ryuu API key is required in Settings.".to_string())?;
            RyuuClient::new(key.to_string())
                .download_lua_package(target_app_id)
                .await
        }
        DlcBundleSource::DepotBox => {
            let key = api_key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .ok_or_else(|| "DepotBox API key is required in Settings.".to_string())?;
            let client = DepotBoxClient::new(key);
            let job = client.start_job(target_app_id).await?;
            client
                .wait_for_package_cancellable(&job, None, |_| {})
                .await
        }
        DlcBundleSource::LuaTools => {
            let client = LuaToolsClient::new();
            let sources = client.available_sources(target_app_id).await?;
            let chosen = sources.first().ok_or_else(|| {
                format!("No LuaTools sources available for App ID {target_app_id}.")
            })?;
            client
                .download_lua_package_from(target_app_id, chosen, Some(display_name))
                .await
        }
    }
}

/// Identifies selected DLCs/soundtracks that have expected depots in
/// `dlc_depot_map` yet received no decryption keys from the base-game bundle.
pub fn dlcs_needing_standalone_bundle(
    entries: &[DlcLuaEntry],
    dlc_depot_map: &HashMap<u32, Vec<u32>>,
) -> Vec<u32> {
    entries
        .iter()
        .filter(|entry| {
            let expects_depots = dlc_depot_map
                .get(&entry.dlc_id)
                .is_some_and(|depots| !depots.is_empty());
            let has_any_key = entry.depots.iter().any(|d| d.decryption_key.is_some());
            expects_depots && !has_any_key
        })
        .map(|entry| entry.dlc_id)
        .collect()
}

/// Upgrades entries in `base_entries` with keyed depots extracted from a
/// standalone DLC/soundtrack package (e.g. Steam `Music` apps whose depots are
/// not shipped inside the parent game's bundle).
pub fn merge_standalone_bundle_entries(
    base_entries: &mut Vec<DlcLuaEntry>,
    standalone_entries: Vec<DlcLuaEntry>,
) {
    for standalone in standalone_entries {
        let standalone_has_key = standalone.depots.iter().any(|d| d.decryption_key.is_some());
        if let Some(existing) = base_entries
            .iter_mut()
            .find(|e| e.dlc_id == standalone.dlc_id)
        {
            let existing_has_key = existing.depots.iter().any(|d| d.decryption_key.is_some());
            if standalone_has_key && !existing_has_key {
                *existing = standalone;
            }
        } else {
            base_entries.push(standalone);
        }
    }
}

/// Downloads the base game package from a configured provider in memory,
/// extracts ONLY the selected DLCs and their depots, and merges them into
/// `<base_app_id>.lua` without injecting `addappid(<base_app_id>)` on owned
/// games. When a selected depot DLC or standalone soundtrack lacks keys in the
/// base bundle, falls back to fetching that DLC's own package from the same
/// provider.
#[allow(clippy::too_many_arguments)]
pub async fn acquire_dlcs_via_bundle(
    steam_root: &Path,
    base_app_id: u32,
    base_name: &str,
    source: DlcBundleSource,
    api_key: Option<&str>,
    dlc_ids: &[u32],
    dlc_depot_map: &HashMap<u32, Vec<u32>>,
    dlc_names: &HashMap<u32, String>,
) -> Result<DlcApplyOutcome, String> {
    if dlc_ids.is_empty() {
        return Err("Select at least one DLC to extract.".into());
    }

    let mut entries: Vec<DlcLuaEntry> = Vec::new();
    let mut manifest_files: Vec<ManifestPackageFile> = Vec::new();
    let mut base_err: Option<String> = None;

    match download_bundle_package(source, api_key, base_app_id, base_name).await {
        Ok(package) => {
            entries = extract_dlc_entries_from_bundle(
                &package.lua_content,
                base_app_id,
                dlc_ids,
                dlc_depot_map,
                dlc_names,
            );
            manifest_files.extend(package.manifest_files);
        }
        Err(err) => {
            crate::desk_log_warn!(
                "dlc",
                "Bundle download failed for base app={} source={:?} (will try standalone fallback): {}",
                base_app_id,
                source,
                err
            );
            base_err = Some(err);
        }
    }

    let fallback_ids: Vec<u32> = if base_err.is_some() {
        dlc_ids
            .iter()
            .copied()
            .filter(|&id| id > 0 && id != base_app_id)
            .collect()
    } else {
        dlcs_needing_standalone_bundle(&entries, dlc_depot_map)
    };

    if !fallback_ids.is_empty() {
        crate::desk_log_info!(
            "dlc",
            "Bundle standalone fallback: base_app={} source={:?} dlcs={:?}",
            base_app_id,
            source,
            fallback_ids
        );
    }

    let mut standalone_ok = 0usize;
    for dlc_id in fallback_ids {
        let display = dlc_names
            .get(&dlc_id)
            .map(String::as_str)
            .unwrap_or(base_name);
        match download_bundle_package(source, api_key, dlc_id, display).await {
            Ok(pkg) => {
                let extracted = extract_dlc_entries_from_bundle(
                    &pkg.lua_content,
                    base_app_id,
                    &[dlc_id],
                    dlc_depot_map,
                    dlc_names,
                );
                merge_standalone_bundle_entries(&mut entries, extracted);
                manifest_files.extend(pkg.manifest_files);
                standalone_ok += 1;
            }
            Err(err) => {
                crate::desk_log_warn!(
                    "dlc",
                    "Bundle standalone fallback failed: base_app={} dlc={} source={:?}: {}",
                    base_app_id,
                    dlc_id,
                    source,
                    err
                );
            }
        }
    }

    if let Some(err) = base_err {
        if standalone_ok == 0 {
            return Err(err);
        }
    }

    commit_dlc_entries(
        steam_root,
        base_app_id,
        entries,
        manifest_files,
        dlc_depot_map,
        true,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dlc::lua_doc::DlcDepotLuaEntry;
    use tempfile::tempdir;

    const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[tokio::test]
    async fn entitlement_add_toggle_remove_preserves_owned_dlc_only_and_cleans_up_empty() {
        let dir = tempdir().expect("tempdir");
        let steam_root = dir.path();
        fs::create_dir_all(steam_root.join("config").join("stplug-in")).unwrap();

        let add = apply_entitlement_dlcs(steam_root, 1000, &[(2001, Some("Pack A".into()))])
            .await
            .expect("add entitlement");
        assert!(add.is_dlc_only_lua);
        assert_eq!(add.added_dlcs, 1);

        let lua_path = steam_root.join("config").join("stplug-in").join("1000.lua");
        let content = fs::read_to_string(&lua_path).unwrap();
        assert!(!content.contains("addappid(1000)"));
        assert!(content.contains("addappid(2001) -- Pack A"));

        let disabled = toggle_dlc_in_lua(steam_root, 1000, 2001, &[], false)
            .await
            .expect("disable");
        assert_eq!(disabled.changed_lines, 1);
        assert!(fs::read_to_string(&lua_path)
            .unwrap()
            .contains("-- addappid(2001)"));

        let removed = remove_dlc_from_lua(steam_root, 1000, 2001, &[])
            .await
            .expect("remove");
        assert!(removed.deleted_empty_file);
        assert!(!lua_path.exists());
    }

    #[tokio::test]
    async fn commit_strips_unverified_manifest_pin_when_manifest_missing_on_disk() {
        let dir = tempdir().expect("tempdir");
        let steam_root = dir.path();
        fs::create_dir_all(steam_root.join("config").join("stplug-in")).unwrap();

        let entry = DlcLuaEntry {
            dlc_id: 2001,
            name: Some("Big DLC".into()),
            depots: vec![DlcDepotLuaEntry {
                depot_id: 2002,
                decryption_key: Some(KEY_A.into()),
                manifest_gid: Some("999999999".into()),
                manifest_size: Some(1234),
            }],
        };

        let outcome = commit_dlc_entries(
            steam_root,
            1000,
            vec![entry],
            Vec::new(),
            &HashMap::new(),
            false,
        )
        .await
        .expect("commit");
        assert_eq!(outcome.added_depots, 1);
        assert_eq!(outcome.staged_manifests, 0);

        let lua_path = steam_root.join("config").join("stplug-in").join("1000.lua");
        let content = fs::read_to_string(&lua_path).unwrap();
        assert!(content.contains(&format!("addappid(2002, 1, \"{KEY_A}\")")));
        assert!(!content.contains("setManifestid(2002"));
    }

    #[test]
    fn standalone_bundle_fallback_identifies_missing_keys_and_upgrades_entries() {
        let mut depot_map: HashMap<u32, Vec<u32>> = HashMap::new();
        depot_map.insert(1403070, vec![1403071]);
        depot_map.insert(2001, vec![2002]);

        let mut base_entries = vec![
            DlcLuaEntry {
                dlc_id: 1403070,
                name: Some("OST".into()),
                depots: Vec::new(), // Base bundle had no key for soundtrack depot 1403071
            },
            DlcLuaEntry {
                dlc_id: 2001,
                name: Some("Normal DLC".into()),
                depots: vec![DlcDepotLuaEntry {
                    depot_id: 2002,
                    decryption_key: Some(KEY_A.into()),
                    manifest_gid: None,
                    manifest_size: None,
                }],
            },
        ];

        let missing = dlcs_needing_standalone_bundle(&base_entries, &depot_map);
        assert_eq!(missing, vec![1403070]);

        let standalone = vec![DlcLuaEntry {
            dlc_id: 1403070,
            name: Some("OST".into()),
            depots: vec![DlcDepotLuaEntry {
                depot_id: 1403071,
                decryption_key: Some(KEY_A.into()),
                manifest_gid: Some("8719023380982046788".into()),
                manifest_size: Some(88_384_447),
            }],
        }];
        merge_standalone_bundle_entries(&mut base_entries, standalone);

        let ost = base_entries.iter().find(|e| e.dlc_id == 1403070).unwrap();
        assert_eq!(ost.depots.len(), 1);
        assert_eq!(ost.depots[0].depot_id, 1403071);
        assert_eq!(ost.depots[0].decryption_key.as_deref(), Some(KEY_A));
    }

    #[tokio::test]
    async fn commit_skips_keyless_depot_dlcs_instead_of_writing_bare_addappid() {
        let dir = tempdir().expect("tempdir");
        let steam_root = dir.path();
        fs::create_dir_all(steam_root.join("config").join("stplug-in")).unwrap();

        let mut expected_depots: HashMap<u32, Vec<u32>> = HashMap::new();
        expected_depots.insert(2071471, vec![2071471]);
        expected_depots.insert(1340390, vec![1340390]);
        expected_depots.insert(4318640, vec![4318640]);

        let entries = vec![
            DlcLuaEntry {
                dlc_id: 2071471,
                name: Some("Real DLC".into()),
                depots: vec![DlcDepotLuaEntry {
                    depot_id: 2071471,
                    decryption_key: Some(KEY_A.into()),
                    manifest_gid: None,
                    manifest_size: None,
                }],
            },
            DlcLuaEntry {
                dlc_id: 1340390,
                name: Some("project_caligula - test DLC".into()),
                depots: Vec::new(), // Bundle + fallback had no key
            },
            DlcLuaEntry {
                dlc_id: 4318640,
                name: Some("Internal DLC".into()),
                depots: vec![DlcDepotLuaEntry {
                    depot_id: 4318640,
                    decryption_key: None,
                    manifest_gid: Some("123456789".into()),
                    manifest_size: None,
                }],
            },
        ];

        let outcome = commit_dlc_entries(
            steam_root,
            529340,
            entries,
            Vec::new(),
            &expected_depots,
            false,
        )
        .await
        .expect("commit");

        assert_eq!(outcome.added_dlcs, 1);
        assert_eq!(outcome.added_depots, 1);
        assert_eq!(outcome.missing_keys_dlcs, vec![1340390, 4318640]);

        let lua_path = steam_root
            .join("config")
            .join("stplug-in")
            .join("529340.lua");
        let content = fs::read_to_string(&lua_path).unwrap();
        assert!(content.contains(&format!("addappid(2071471, 1, \"{KEY_A}\")")));
        assert!(
            !content.contains("1340390"),
            "keyless depot DLC 1340390 must not be written to Lua"
        );
        assert!(
            !content.contains("4318640"),
            "keyless depot DLC 4318640 must not be written to Lua"
        );
    }

    #[tokio::test]
    async fn commit_all_keyless_depot_dlcs_leaves_disk_untouched() {
        let dir = tempdir().expect("tempdir");
        let steam_root = dir.path();
        fs::create_dir_all(steam_root.join("config").join("stplug-in")).unwrap();

        let mut expected_depots: HashMap<u32, Vec<u32>> = HashMap::new();
        expected_depots.insert(1340390, vec![1340390]);

        let entries = vec![DlcLuaEntry {
            dlc_id: 1340390,
            name: Some("project_caligula - test DLC".into()),
            depots: Vec::new(),
        }];

        let outcome = commit_dlc_entries(
            steam_root,
            529340,
            entries,
            Vec::new(),
            &expected_depots,
            false,
        )
        .await
        .expect("commit");

        assert_eq!(outcome.added_dlcs, 0);
        assert_eq!(outcome.added_depots, 0);
        assert_eq!(outcome.missing_keys_dlcs, vec![1340390]);

        let lua_path = steam_root
            .join("config")
            .join("stplug-in")
            .join("529340.lua");
        assert!(
            !lua_path.exists(),
            "Lua file must not be created when every selected depot DLC lacks a key"
        );
    }

    #[tokio::test]
    async fn commit_allows_keyless_depot_dlc_when_existing_lua_already_has_key() {
        let dir = tempdir().expect("tempdir");
        let steam_root = dir.path();
        let plugin_dir = steam_root.join("config").join("stplug-in");
        fs::create_dir_all(&plugin_dir).unwrap();
        let lua_path = plugin_dir.join("529340.lua");
        fs::write(&lua_path, format!("addappid(2071471, 1, \"{KEY_A}\")\n")).unwrap();

        let mut expected_depots: HashMap<u32, Vec<u32>> = HashMap::new();
        expected_depots.insert(2071471, vec![2071471]);

        let entries = vec![DlcLuaEntry {
            dlc_id: 2071471,
            name: Some("Existing Keyed DLC".into()),
            depots: Vec::new(),
        }];

        let outcome = commit_dlc_entries(
            steam_root,
            529340,
            entries,
            Vec::new(),
            &expected_depots,
            false,
        )
        .await
        .expect("commit");

        assert_eq!(outcome.added_dlcs, 1);
        assert!(outcome.missing_keys_dlcs.is_empty());
        let content = fs::read_to_string(&lua_path).unwrap();
        assert!(content.contains(&format!("addappid(2071471, 1, \"{KEY_A}\")")));
    }

    #[tokio::test]
    async fn commit_surfaces_manifest_staging_failure_without_writing_broken_pin() {
        let dir = tempdir().expect("tempdir");
        let steam_root = dir.path();
        fs::create_dir_all(steam_root.join("config").join("stplug-in")).unwrap();

        let mut expected_depots: HashMap<u32, Vec<u32>> = HashMap::new();
        expected_depots.insert(2071471, vec![2071471]);

        let entries = vec![DlcLuaEntry {
            dlc_id: 2071471,
            name: Some("DLC With Bad Manifest".into()),
            depots: vec![DlcDepotLuaEntry {
                depot_id: 2071471,
                decryption_key: Some(KEY_A.into()),
                manifest_gid: Some("123456789".into()),
                manifest_size: None,
            }],
        }];
        let bundled = vec![ManifestPackageFile {
            file_name: "2071471_123456789.manifest".to_string(),
            bytes: b"not-a-manifest".to_vec(),
        }];

        let outcome = commit_dlc_entries(
            steam_root,
            529340,
            entries,
            bundled,
            &expected_depots,
            false,
        )
        .await
        .expect("commit");

        assert_eq!(outcome.staged_manifests, 0);
        assert!(
            outcome.message.contains("Failed to stage 1 manifest(s)"),
            "expected staging failure in message, got: {}",
            outcome.message
        );
        let content = fs::read_to_string(
            steam_root
                .join("config")
                .join("stplug-in")
                .join("529340.lua"),
        )
        .unwrap();
        assert!(content.contains(&format!("addappid(2071471, 1, \"{KEY_A}\")")));
        assert!(
            !content.contains("setManifestid"),
            "must not write setManifestid when manifest failed to stage: {content}"
        );
    }
}
