//! DLC catalog discovery (`api.steamcmd.net` + Steam Store `appdetails` +
//! `IStoreBrowseService/GetItems`) and local status projection (Lua +
//! `depotcache` + read-only ACF `InstalledDepots` / `DisabledDLC`).

pub use super::steamcmd::resolve_dlc_depot_map;
use super::steamcmd::{
    cache_merged_dlc_depots, collect_extra_listofdlc_probe_ids, collect_own_depot_probe_ids,
    fetch_steamcmd_appinfo, json_non_empty_str, json_u32, merge_dlc_own_depots,
    probe_steamcmd_batch, SteamCmdAppInfo, STEAMCMD_TIMEOUT_SECS,
};
use crate::dlc::lua_doc::{inspect_dlc_lua, DlcLuaState};
use crate::manifest::pins::DepotManifestPin;
use crate::manifest::resolver::manifest_file_name;
use crate::providers::http;
use crate::steam::acf::SteamAcfEditor;
use crate::steam::api::{fetch_app_details, AppDetailsEnvelope};
use crate::steam::compat::SteamCompat;
use crate::steam::store_items;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlcKind {
    Entitlement,
    Depot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlcLocalStatus {
    Installed,
    Added,
    Disabled,
    NeedsManifest,
    Missing,
    Unreleased,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlcDepotMeta {
    pub depot_id: u32,
    pub manifest_gid: Option<String>,
    pub size_bytes: Option<u64>,
    pub os_list: Option<String>,
    pub has_key: bool,
    pub has_local_manifest: bool,
    pub installed_in_acf: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlcCatalogEntry {
    pub app_id: u32,
    pub name: String,
    pub image_url: String,
    pub kind: DlcKind,
    pub status: DlcLocalStatus,
    pub size_bytes: Option<u64>,
    pub depots: Vec<DlcDepotMeta>,
    pub in_lua_active: bool,
    pub in_lua_disabled: bool,
    pub disabled_in_steam_acf: bool,
}

#[derive(Debug, Clone)]
pub struct DiscoveredDlcCatalog {
    pub base_app_id: u32,
    pub base_name: String,
    pub has_lua: bool,
    pub is_dlc_only_lua: bool,
    pub entries: Vec<DlcCatalogEntry>,
}

fn is_windows_compatible(os_list: Option<&str>) -> bool {
    let Some(raw) = os_list.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    raw.split(',')
        .any(|token| token.trim().eq_ignore_ascii_case("windows"))
}

fn compute_windows_size(depots: &[DlcDepotMeta]) -> Option<u64> {
    let win_sizes: Vec<u64> = depots
        .iter()
        .filter(|d| is_windows_compatible(d.os_list.as_deref()))
        .filter_map(|d| d.size_bytes)
        .collect();
    if !win_sizes.is_empty() {
        return Some(win_sizes.into_iter().sum());
    }
    let any_sizes: Vec<u64> = depots.iter().filter_map(|d| d.size_bytes).collect();
    if any_sizes.is_empty() {
        None
    } else {
        Some(any_sizes.into_iter().sum())
    }
}

/// Inputs combined by [`build_dlc_entries`] to assemble the DLC catalog view.
pub struct CatalogBuildInput<'a> {
    pub base_app_id: u32,
    pub steamcmd: Option<&'a SteamCmdAppInfo>,
    pub store_dlc_ids: &'a [u32],
    pub verified_extra_dlcs: &'a HashSet<u32>,
    pub rejected_extra_dlcs: &'a HashSet<u32>,
    pub forced_depot_dlcs: &'a HashSet<u32>,
    pub names: &'a HashMap<u32, String>,
    pub images: &'a HashMap<u32, String>,
    pub lua_state: &'a DlcLuaState,
    pub local_manifests: &'a HashSet<(u32, String)>,
    pub acf_installed_depots: &'a HashSet<u32>,
    pub acf_disabled_dlcs: &'a BTreeSet<u32>,
}

/// Pure catalog assembler combining remote metadata with local Lua, depotcache,
/// and read-only ACF state.
pub fn build_dlc_entries(input: &CatalogBuildInput<'_>) -> Vec<DlcCatalogEntry> {
    let CatalogBuildInput {
        base_app_id,
        steamcmd,
        store_dlc_ids,
        verified_extra_dlcs,
        rejected_extra_dlcs,
        forced_depot_dlcs,
        names,
        images,
        lua_state,
        local_manifests,
        acf_installed_depots,
        acf_disabled_dlcs,
    } = *input;
    let store_set: HashSet<u32> = store_dlc_ids.iter().copied().collect();
    let mut all_dlc_depot_ids: HashSet<u32> = HashSet::new();
    let mut base_depot_ids: HashSet<u32> = HashSet::new();
    let mut candidate_ids: BTreeSet<u32> = BTreeSet::new();

    if let Some(sc) = steamcmd {
        base_depot_ids.extend(sc.base_depot_ids.iter().copied());
        for &id in &sc.list_of_dlc {
            candidate_ids.insert(id);
        }
        for (&dlc_id, depots) in &sc.dlc_depots {
            candidate_ids.insert(dlc_id);
            for d in depots {
                if d.depot_id != dlc_id {
                    all_dlc_depot_ids.insert(d.depot_id);
                }
            }
        }
    }

    for &id in store_dlc_ids {
        if id > 0 && id != base_app_id {
            candidate_ids.insert(id);
        }
    }

    // Include any DLCs already declared in the local Lua (excluding base app and
    // known depots) so users can always toggle or remove them even if delisted.
    for &id in lua_state
        .active_app_ids
        .iter()
        .chain(lua_state.disabled_app_ids.iter())
    {
        if id > 0
            && id != base_app_id
            && !base_depot_ids.contains(&id)
            && !all_dlc_depot_ids.contains(&id)
            && !lua_state.keyed_depots.contains_key(&id)
            && !lua_state.disabled_keyed_depots.contains_key(&id)
        {
            candidate_ids.insert(id);
        }
    }

    let mut entries = Vec::new();
    for dlc_id in candidate_ids {
        let raw_depots = steamcmd
            .and_then(|sc| sc.dlc_depots.get(&dlc_id))
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let has_real_depot = raw_depots.iter().any(|d| d.public_gid.is_some());
        let in_lua_active = lua_state.active_app_ids.contains(&dlc_id);
        let in_lua_disabled = lua_state.disabled_app_ids.contains(&dlc_id);
        let disabled_in_steam_acf = acf_disabled_dlcs.contains(&dlc_id);

        let is_unreleased_extra = !store_set.is_empty()
            && !store_set.contains(&dlc_id)
            && !in_lua_active
            && !in_lua_disabled
            && rejected_extra_dlcs.contains(&dlc_id);

        // Filter out unverified/phantom entries absent from the Store list when
        // they have no real depot and are not already in Lua. Rejected entries
        // backed by a real depot stay visible as `Unreleased` ("No Release") so
        // the list has no silent omissions while keeping them unselectable.
        if !store_set.is_empty()
            && !store_set.contains(&dlc_id)
            && !verified_extra_dlcs.contains(&dlc_id)
            && !has_real_depot
            && !in_lua_active
            && !in_lua_disabled
        {
            continue;
        }

        let depots: Vec<DlcDepotMeta> = raw_depots
            .iter()
            .filter(|d| d.public_gid.is_some())
            .map(|d| {
                let has_key = lua_state.keyed_depots.contains_key(&d.depot_id);
                let has_local_manifest = d
                    .public_gid
                    .as_ref()
                    .is_some_and(|gid| local_manifests.contains(&(d.depot_id, gid.clone())))
                    || lua_state
                        .pinned_manifests
                        .get(&d.depot_id)
                        .is_some_and(|gid| local_manifests.contains(&(d.depot_id, gid.clone())));
                let installed_in_acf = acf_installed_depots.contains(&d.depot_id);
                DlcDepotMeta {
                    depot_id: d.depot_id,
                    manifest_gid: d.public_gid.clone(),
                    size_bytes: d.public_size,
                    os_list: d.os_list.clone(),
                    has_key,
                    has_local_manifest,
                    installed_in_acf,
                }
            })
            .collect();

        let kind = if !depots.is_empty() || forced_depot_dlcs.contains(&dlc_id) {
            DlcKind::Depot
        } else {
            DlcKind::Entitlement
        };

        let size_bytes = compute_windows_size(&depots);

        let status = if is_unreleased_extra {
            DlcLocalStatus::Unreleased
        } else if in_lua_disabled || disabled_in_steam_acf {
            DlcLocalStatus::Disabled
        } else if kind == DlcKind::Entitlement {
            if in_lua_active {
                DlcLocalStatus::Installed
            } else {
                DlcLocalStatus::Missing
            }
        } else {
            let relevant: Vec<&DlcDepotMeta> = {
                let win: Vec<&DlcDepotMeta> = depots
                    .iter()
                    .filter(|d| is_windows_compatible(d.os_list.as_deref()))
                    .collect();
                if win.is_empty() {
                    depots.iter().collect()
                } else {
                    win
                }
            };
            let all_installed = !relevant.is_empty() && relevant.iter().all(|d| d.installed_in_acf);
            let all_ready =
                !relevant.is_empty() && relevant.iter().all(|d| d.has_key && d.has_local_manifest);
            let any_present = in_lua_active || relevant.iter().any(|d| d.has_key);

            if all_installed {
                DlcLocalStatus::Installed
            } else if in_lua_active && all_ready {
                DlcLocalStatus::Added
            } else if any_present {
                DlcLocalStatus::NeedsManifest
            } else {
                DlcLocalStatus::Missing
            }
        };

        let name = names
            .get(&dlc_id)
            .cloned()
            .unwrap_or_else(|| format!("DLC {dlc_id}"));
        let image_url = images.get(&dlc_id).cloned().unwrap_or_default();

        entries.push(DlcCatalogEntry {
            app_id: dlc_id,
            name,
            image_url,
            kind,
            status,
            size_bytes,
            depots,
            in_lua_active,
            in_lua_disabled,
            disabled_in_steam_acf,
        });
    }

    entries.sort_by_key(|a| a.name.to_lowercase());
    entries
}

fn scan_local_manifests(steam_root: &Path) -> HashSet<(u32, String)> {
    let mut set = HashSet::new();
    for dir in [
        steam_root.join("depotcache"),
        steam_root.join("config").join("depotcache"),
    ] {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some((depot_id, gid)) = crate::manifest::resolver::parse_manifest_filename(&name)
            {
                set.insert((depot_id, gid));
            }
        }
    }
    set
}

pub fn local_manifest_exists(steam_root: &Path, depot_id: u32, gid: &str) -> bool {
    let pin = DepotManifestPin {
        depot_id,
        manifest_id: gid.to_string(),
    };
    let file_name = manifest_file_name(&pin);
    steam_root.join("depotcache").join(&file_name).is_file()
        || steam_root
            .join("config")
            .join("depotcache")
            .join(&file_name)
            .is_file()
}

struct LocalDlcState {
    has_lua: bool,
    lua_state: DlcLuaState,
    local_manifests: HashSet<(u32, String)>,
    acf_installed_depots: HashSet<u32>,
    acf_disabled_dlcs: BTreeSet<u32>,
}

struct ExtraDlcProbeResult {
    verified: HashSet<u32>,
    rejected: HashSet<u32>,
    forced_depot: HashSet<u32>,
    names: HashMap<u32, String>,
}

fn extract_store_app_details(
    appdetails_opt: Option<AppDetailsEnvelope>,
) -> (Option<String>, Vec<u32>, Option<String>) {
    appdetails_opt
        .and_then(|env| env.data)
        .map(|data| {
            let name = data.get("name").and_then(json_non_empty_str);
            let dlcs = data
                .get("dlc")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(json_u32).collect::<Vec<u32>>())
                .unwrap_or_default();
            let image = data
                .get("header_image")
                .and_then(json_non_empty_str)
                .or_else(|| data.get("capsule_image").and_then(json_non_empty_str));
            (name, dlcs, image)
        })
        .unwrap_or((None, Vec::new(), None))
}

fn load_local_dlc_state(
    steam_root: &Path,
    library_path: Option<&Path>,
    base_app_id: u32,
) -> LocalDlcState {
    let compat = SteamCompat::new(&steam_root.to_string_lossy());
    let lua_path = compat.get_plugin_dir().join(format!("{base_app_id}.lua"));
    let (has_lua, lua_state) = match fs::read_to_string(&lua_path) {
        Ok(content) => (true, inspect_dlc_lua(&content, base_app_id)),
        Err(_) => (
            false,
            DlcLuaState {
                is_dlc_only: true,
                ..Default::default()
            },
        ),
    };

    let local_manifests = scan_local_manifests(steam_root);
    let (acf_installed_depots, acf_disabled_dlcs) = if let Some(lib_path) = library_path {
        let editor = SteamAcfEditor::for_app(lib_path, base_app_id);
        let installed: HashSet<u32> = editor
            .installed_depot_manifests()
            .into_iter()
            .map(|(depot_id, _)| depot_id)
            .collect();
        let disabled = editor.disabled_dlc_ids();
        (installed, disabled)
    } else {
        (HashSet::new(), BTreeSet::new())
    };

    LocalDlcState {
        has_lua,
        lua_state,
        local_manifests,
        acf_installed_depots,
        acf_disabled_dlcs,
    }
}

/// Probes `listofdlc` entries absent from the Store list (e.g. delisted or
/// hidden pre-order DLCs) via SteamCMD so released/retired DLCs are kept and
/// genuinely unreleased or empty phantom entries are filtered out.
async fn probe_extra_listofdlc(
    base_app_id: u32,
    steamcmd: &mut Option<SteamCmdAppInfo>,
    store_dlc_ids: &[u32],
    lua_state: &DlcLuaState,
    force_refresh: bool,
) -> ExtraDlcProbeResult {
    let mut result = ExtraDlcProbeResult {
        verified: HashSet::new(),
        rejected: HashSet::new(),
        forced_depot: HashSet::new(),
        names: HashMap::new(),
    };
    if store_dlc_ids.is_empty() {
        return result;
    }

    let store_set: HashSet<u32> = store_dlc_ids.iter().copied().collect();
    let extra_candidates: Vec<u32> = steamcmd
        .as_ref()
        .map(|sc| collect_extra_listofdlc_probe_ids(sc, &store_set, lua_state))
        .unwrap_or_default();
    if extra_candidates.is_empty() {
        return result;
    }

    let candidate_count = extra_candidates.len();
    let mut kept_count = 0usize;
    let mut filtered_count = 0usize;
    for (id, dlc_info) in probe_steamcmd_batch(extra_candidates, force_refresh).await {
        if let Some(n) = dlc_info.name.as_ref().filter(|s| !s.trim().is_empty()) {
            result.names.insert(id, n.clone());
        }
        if dlc_info.is_released_non_empty_dlc() {
            kept_count += 1;
            result.verified.insert(id);
            if dlc_info.is_music() {
                result.forced_depot.insert(id);
            }
            let merged = steamcmd
                .as_mut()
                .map_or(0, |sc| merge_dlc_own_depots(sc, id, &dlc_info));
            crate::desk_log_debug!(
                "dlc",
                "Extra listofdlc kept: app={} dlc={} name={:?} release_state={:?} retired={} music={} merged_depots={}",
                base_app_id,
                id,
                dlc_info.name,
                dlc_info.release_state,
                dlc_info.is_retired,
                dlc_info.is_music(),
                merged
            );
        } else {
            filtered_count += 1;
            result.rejected.insert(id);
            let has_real_depot = steamcmd.as_ref().is_some_and(|sc| {
                sc.dlc_depots
                    .get(&id)
                    .is_some_and(|ds| ds.iter().any(|d| d.public_gid.is_some()))
            });
            crate::desk_log_info!(
                "dlc",
                "Extra listofdlc unreleased: app={} dlc={} name={:?} release_state={:?} has_real_depot={}",
                base_app_id,
                id,
                dlc_info.name,
                dlc_info.release_state,
                has_real_depot
            );
        }
    }
    let mut rejected_sorted: Vec<u32> = result.rejected.iter().copied().collect();
    rejected_sorted.sort_unstable();
    crate::desk_log_info!(
        "dlc",
        "Extra listofdlc probe: app={} candidates={} kept={} filtered={} unreachable={} rejected_ids={:?}",
        base_app_id,
        candidate_count,
        kept_count,
        filtered_count,
        candidate_count.saturating_sub(kept_count + filtered_count),
        rejected_sorted
    );
    result
}

async fn enrich_dlc_metadata(
    base_app_id: u32,
    dlc_ids: &[u32],
    steamcmd: &mut Option<SteamCmdAppInfo>,
    base_image_url: Option<&str>,
    force_refresh: bool,
    forced_depot_dlcs: &mut HashSet<u32>,
    names: &mut HashMap<u32, String>,
) -> HashMap<u32, String> {
    let mut images: HashMap<u32, String> = HashMap::new();
    if dlc_ids.is_empty() {
        return images;
    }

    let metas = store_items::fetch_store_items_for_country(dlc_ids.to_vec(), "US").await;
    for (id, meta) in metas {
        if meta.kind.eq_ignore_ascii_case("music") {
            forced_depot_dlcs.insert(id);
        }
        if let Some(n) = meta.name.filter(|s| !s.trim().is_empty()) {
            names.insert(id, n);
        }
        if let Some(img) = meta.hero_image_url.or(meta.library_capsule_url) {
            images.insert(id, img);
        }
    }

    if let Some(ref mut sc) = steamcmd {
        let probe_ids = collect_own_depot_probe_ids(sc, dlc_ids, forced_depot_dlcs);
        if !probe_ids.is_empty() {
            let probed_count = probe_ids.len();
            let mut merged_depots_total = 0usize;
            let mut merged_dlcs = 0usize;
            for (id, dlc_info) in probe_steamcmd_batch(probe_ids, force_refresh).await {
                if dlc_info.is_music() {
                    forced_depot_dlcs.insert(id);
                }
                if let std::collections::hash_map::Entry::Vacant(slot) = names.entry(id) {
                    if let Some(n) = dlc_info.name.as_ref().filter(|s| !s.trim().is_empty()) {
                        slot.insert(n.clone());
                    }
                }
                let added = merge_dlc_own_depots(sc, id, &dlc_info);
                if added > 0 {
                    merged_depots_total += added;
                    merged_dlcs += 1;
                    crate::desk_log_debug!(
                        "dlc",
                        "Own-depot probe: app={} dlc={} music={} merged_depots={}",
                        base_app_id,
                        id,
                        dlc_info.is_music(),
                        added
                    );
                }
            }
            crate::desk_log_info!(
                "dlc",
                "Own-depot probe: app={} has_depots_in_dlc={} probed={} dlcs_with_depots={} merged_depots={}",
                base_app_id,
                sc.has_depots_in_dlc,
                probed_count,
                merged_dlcs,
                merged_depots_total
            );
        }
    }

    // Hidden or pre-purchase DLCs have no Steam Store page, so GetItems returns
    // neither artwork nor a display name. Fall back to the base game's header
    // thumbnail and, for a small number of unnamed DLCs, resolve names via SteamCMD.
    if let Some(fallback_img) = base_image_url {
        for &id in dlc_ids {
            images.entry(id).or_insert_with(|| fallback_img.to_string());
        }
    }
    let unnamed: Vec<u32> = dlc_ids
        .iter()
        .copied()
        .filter(|id| !names.contains_key(id))
        .take(8)
        .collect();
    if !unnamed.is_empty() {
        for (id, info) in probe_steamcmd_batch(unnamed, false).await {
            if let Some(n) = info.name.filter(|s| !s.trim().is_empty()) {
                names.insert(id, n);
            }
        }
    }

    images
}

/// Discovers all DLCs for `base_app_id`, enriching names/covers and local state.
pub async fn discover_game_dlcs(
    steam_root: &Path,
    library_path: Option<&Path>,
    base_app_id: u32,
    fallback_base_name: &str,
    force_refresh: bool,
) -> Result<DiscoveredDlcCatalog, String> {
    let steamcmd_fut = fetch_steamcmd_appinfo(base_app_id, force_refresh);
    let appdetails_fut = async {
        let client = http::shared_client(STEAMCMD_TIMEOUT_SECS);
        fetch_app_details(&client, base_app_id).await.ok()
    };

    let (steamcmd_res, appdetails_opt) = tokio::join!(steamcmd_fut, appdetails_fut);
    if let Err(ref err) = steamcmd_res {
        crate::desk_log_warn!(
            "dlc",
            "Discover DLCs: SteamCMD fetch failed for app={}: {}",
            base_app_id,
            err
        );
    }
    let mut steamcmd = steamcmd_res.ok();
    let (store_name, store_dlc_ids, base_image_url) = extract_store_app_details(appdetails_opt);

    crate::desk_log_info!(
        "dlc",
        "Discover DLCs: app={} force_refresh={} steamcmd_ok={} listofdlc={} store_dlcs={} has_depots_in_dlc={}",
        base_app_id,
        force_refresh,
        steamcmd.is_some(),
        steamcmd.as_ref().map_or(0, |s| s.list_of_dlc.len()),
        store_dlc_ids.len(),
        steamcmd.as_ref().is_some_and(|s| s.has_depots_in_dlc)
    );

    let local = load_local_dlc_state(steam_root, library_path, base_app_id);
    let mut extra = probe_extra_listofdlc(
        base_app_id,
        &mut steamcmd,
        &store_dlc_ids,
        &local.lua_state,
        force_refresh,
    )
    .await;

    // Collect candidate IDs first so we can batch-fetch names & covers in one
    // `IStoreBrowseService/GetItems/v1` call.
    let empty_map = HashMap::new();
    let pre_entries = build_dlc_entries(&CatalogBuildInput {
        base_app_id,
        steamcmd: steamcmd.as_ref(),
        store_dlc_ids: &store_dlc_ids,
        verified_extra_dlcs: &extra.verified,
        rejected_extra_dlcs: &extra.rejected,
        forced_depot_dlcs: &extra.forced_depot,
        names: &empty_map,
        images: &empty_map,
        lua_state: &local.lua_state,
        local_manifests: &local.local_manifests,
        acf_installed_depots: &local.acf_installed_depots,
        acf_disabled_dlcs: &local.acf_disabled_dlcs,
    });
    let dlc_ids: Vec<u32> = pre_entries.iter().map(|e| e.app_id).collect();

    let images = enrich_dlc_metadata(
        base_app_id,
        &dlc_ids,
        &mut steamcmd,
        base_image_url.as_deref(),
        force_refresh,
        &mut extra.forced_depot,
        &mut extra.names,
    )
    .await;

    if let Some(ref sc) = steamcmd {
        if !sc.dlc_depots.is_empty() {
            cache_merged_dlc_depots(base_app_id, sc);
        }
    }

    let entries = build_dlc_entries(&CatalogBuildInput {
        base_app_id,
        steamcmd: steamcmd.as_ref(),
        store_dlc_ids: &store_dlc_ids,
        verified_extra_dlcs: &extra.verified,
        rejected_extra_dlcs: &extra.rejected,
        forced_depot_dlcs: &extra.forced_depot,
        names: &extra.names,
        images: &images,
        lua_state: &local.lua_state,
        local_manifests: &local.local_manifests,
        acf_installed_depots: &local.acf_installed_depots,
        acf_disabled_dlcs: &local.acf_disabled_dlcs,
    });

    let entitlement_count = entries
        .iter()
        .filter(|e| e.kind == DlcKind::Entitlement)
        .count();
    let depot_count = entries.len().saturating_sub(entitlement_count);
    crate::desk_log_info!(
        "dlc",
        "Catalog ready: app={} total={} entitlement={} depot={} forced_depot={} has_lua={} dlc_only={}",
        base_app_id,
        entries.len(),
        entitlement_count,
        depot_count,
        extra.forced_depot.len(),
        local.has_lua,
        local.lua_state.is_dlc_only
    );

    let base_name = store_name
        .or_else(|| steamcmd.as_ref().and_then(|s| s.name.clone()))
        .unwrap_or_else(|| fallback_base_name.to_string());

    Ok(DiscoveredDlcCatalog {
        base_app_id,
        base_name,
        has_lua: local.has_lua,
        is_dlc_only_lua: local.lua_state.is_dlc_only,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::super::steamcmd::{parse_steamcmd_json, RawDepotInfo};
    use super::*;
    use serde_json::json;

    #[test]
    fn build_entries_filters_phantom_dlcs_and_computes_windows_size_and_statuses() {
        let mut sc = SteamCmdAppInfo {
            name: Some("Base".into()),
            list_of_dlc: vec![2001, 2002, 2003, 9999],
            ..Default::default()
        };
        sc.dlc_depots.insert(
            2002,
            vec![
                RawDepotInfo {
                    depot_id: 20021,
                    public_gid: Some("555".into()),
                    public_size: Some(1024),
                    os_list: Some("windows".into()),
                },
                RawDepotInfo {
                    depot_id: 20022,
                    public_gid: Some("666".into()),
                    public_size: Some(4096),
                    os_list: Some("linux".into()),
                },
            ],
        );

        let lua_state = inspect_dlc_lua(
            "addappid(2001)\naddappid(2002)\naddappid(20021, 1, \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\")\n-- addappid(2003)\n",
            1000,
        );
        let mut local_manifests = HashSet::new();
        local_manifests.insert((20021, "555".to_string()));

        // Store lists 2001, 2002, 2003 — 9999 is a phantom/unreleased entry.
        let empty_set = HashSet::new();
        let empty_map = HashMap::new();
        let empty_btreeset = BTreeSet::new();
        let entries = build_dlc_entries(&CatalogBuildInput {
            base_app_id: 1000,
            steamcmd: Some(&sc),
            store_dlc_ids: &[2001, 2002, 2003],
            verified_extra_dlcs: &empty_set,
            rejected_extra_dlcs: &empty_set,
            forced_depot_dlcs: &empty_set,
            names: &empty_map,
            images: &empty_map,
            lua_state: &lua_state,
            local_manifests: &local_manifests,
            acf_installed_depots: &empty_set,
            acf_disabled_dlcs: &empty_btreeset,
        });

        assert_eq!(entries.len(), 3);
        let e2001 = entries.iter().find(|e| e.app_id == 2001).unwrap();
        assert_eq!(e2001.kind, DlcKind::Entitlement);
        assert_eq!(e2001.status, DlcLocalStatus::Installed);

        let e2002 = entries.iter().find(|e| e.app_id == 2002).unwrap();
        assert_eq!(e2002.kind, DlcKind::Depot);
        assert_eq!(e2002.size_bytes, Some(1024)); // Windows only, not 1024+4096
        assert_eq!(e2002.status, DlcLocalStatus::Added);

        let e2003 = entries.iter().find(|e| e.app_id == 2003).unwrap();
        assert_eq!(e2003.status, DlcLocalStatus::Disabled);
    }

    #[test]
    fn parse_acf_disabled_dlc_reads_userconfig_and_falls_back_to_mountedconfig() {
        let acf = r#"
"AppState"
{
	"appid"		"1000"
	"UserConfig"
	{
		"language"		"english"
		"DisabledDLC"		"2001, 2002"
	}
}
"#;
        let ids = SteamAcfEditor::parse_disabled_dlc_ids(acf);
        assert!(ids.contains(&2001));
        assert!(ids.contains(&2002));
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn merge_dlc_own_depots_attaches_and_deduplicates_without_polluting_base_depots() {
        let mut base = SteamCmdAppInfo {
            name: Some("Base Game".into()),
            list_of_dlc: vec![2005],
            has_depots_in_dlc: true,
            ..Default::default()
        };
        base.base_depot_ids.insert(1001);

        let dlc = SteamCmdAppInfo {
            name: Some("Expansion DLC".into()),
            own_depots: vec![
                RawDepotInfo {
                    depot_id: 1001, // base depot collision -> must be ignored
                    public_gid: Some("111".into()),
                    public_size: Some(9999),
                    os_list: Some("windows".into()),
                },
                RawDepotInfo {
                    depot_id: 2005,
                    public_gid: Some("555".into()),
                    public_size: Some(4096),
                    os_list: Some("windows".into()),
                },
            ],
            ..Default::default()
        };

        assert_eq!(merge_dlc_own_depots(&mut base, 2005, &dlc), 1);
        // Merging again is idempotent (deduplicated).
        assert_eq!(merge_dlc_own_depots(&mut base, 2005, &dlc), 0);

        let empty_set = HashSet::new();
        let empty_map = HashMap::new();
        let empty_btreeset = BTreeSet::new();
        let empty_lua = DlcLuaState::default();
        let entries = build_dlc_entries(&CatalogBuildInput {
            base_app_id: 1000,
            steamcmd: Some(&base),
            store_dlc_ids: &[2005],
            verified_extra_dlcs: &empty_set,
            rejected_extra_dlcs: &empty_set,
            forced_depot_dlcs: &empty_set,
            names: &empty_map,
            images: &empty_map,
            lua_state: &empty_lua,
            local_manifests: &HashSet::new(),
            acf_installed_depots: &empty_set,
            acf_disabled_dlcs: &empty_btreeset,
        });
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, DlcKind::Depot);
        assert_eq!(entries[0].size_bytes, Some(4096));
    }

    #[test]
    fn build_entries_keeps_verified_delisted_dlcs_and_filters_unreleased_phantoms() {
        let sc = SteamCmdAppInfo {
            name: Some("Ready or Not".into()),
            list_of_dlc: vec![1844910, 3015760, 9999001],
            ..Default::default()
        };
        let verified_extra: HashSet<u32> = [1844910].into_iter().collect();
        let names: HashMap<u32, String> = [
            (1844910, "Ready or Not: Supporter Edition".into()),
            (3015760, "Ready or Not: Home Invasion".into()),
        ]
        .into_iter()
        .collect();

        let empty_set = HashSet::new();
        let empty_map = HashMap::new();
        let empty_btreeset = BTreeSet::new();
        let empty_lua = DlcLuaState::default();
        let entries = build_dlc_entries(&CatalogBuildInput {
            base_app_id: 1144200,
            steamcmd: Some(&sc),
            store_dlc_ids: &[3015760],
            verified_extra_dlcs: &verified_extra,
            rejected_extra_dlcs: &empty_set,
            forced_depot_dlcs: &empty_set,
            names: &names,
            images: &empty_map,
            lua_state: &empty_lua,
            local_manifests: &HashSet::new(),
            acf_installed_depots: &empty_set,
            acf_disabled_dlcs: &empty_btreeset,
        });

        let ids: Vec<u32> = entries.iter().map(|e| e.app_id).collect();
        assert!(ids.contains(&1844910));
        assert!(ids.contains(&3015760));
        assert!(!ids.contains(&9999001));
    }

    #[test]
    fn soundtrack_app_is_classified_as_depot_with_own_depots_and_even_when_probe_empty() {
        let ost = parse_steamcmd_json(
            1403070,
            &json!({
                "data": {
                    "1403070": {
                        "common": {
                            "name": "A Monster's Expedition Soundtrack",
                            "type": "Music",
                            "releasestate": "released"
                        },
                        "depots": {
                            "1403071": {
                                "manifests": {
                                    "public": { "gid": "8719023380982046788", "size": "88384447" }
                                }
                            }
                        }
                    }
                }
            }),
        )
        .expect("ost json");
        assert!(ost.is_music());
        assert_eq!(ost.own_depots.len(), 1);
        assert_eq!(ost.own_depots[0].depot_id, 1403071);

        let mut base = SteamCmdAppInfo {
            name: Some("A Monster's Expedition".into()),
            ..Default::default()
        };
        assert_eq!(merge_dlc_own_depots(&mut base, 1403070, &ost), 1);

        let forced_depot: HashSet<u32> = [1403070, 1476780].into_iter().collect();
        let lua_state = inspect_dlc_lua("addappid(1476780)\n", 1052990);
        let empty_set = HashSet::new();
        let empty_map = HashMap::new();
        let empty_btreeset = BTreeSet::new();
        let entries = build_dlc_entries(&CatalogBuildInput {
            base_app_id: 1052990,
            steamcmd: Some(&base),
            store_dlc_ids: &[1403070, 1476780],
            verified_extra_dlcs: &empty_set,
            rejected_extra_dlcs: &empty_set,
            forced_depot_dlcs: &forced_depot,
            names: &empty_map,
            images: &empty_map,
            lua_state: &lua_state,
            local_manifests: &HashSet::new(),
            acf_installed_depots: &empty_set,
            acf_disabled_dlcs: &empty_btreeset,
        });

        let e_ost = entries.iter().find(|e| e.app_id == 1403070).unwrap();
        assert_eq!(e_ost.kind, DlcKind::Depot);
        assert_eq!(e_ost.size_bytes, Some(88384447));
        assert_eq!(e_ost.status, DlcLocalStatus::Missing);

        // Even if probe returned no depots, a music app must never become Entitlement.
        let e_empty_ost = entries.iter().find(|e| e.app_id == 1476780).unwrap();
        assert_eq!(e_empty_ost.kind, DlcKind::Depot);
        assert_eq!(e_empty_ost.status, DlcLocalStatus::NeedsManifest);
    }

    #[test]
    fn build_entries_marks_rejected_unreleased_depot_dlc_as_unreleased_unless_in_lua() {
        let mut dlc_depots = HashMap::new();
        dlc_depots.insert(
            1340390,
            vec![RawDepotInfo {
                depot_id: 1340390,
                public_gid: Some("5897262907736816768".into()),
                public_size: Some(1024),
                os_list: None,
            }],
        );
        dlc_depots.insert(
            2071471,
            vec![RawDepotInfo {
                depot_id: 2071471,
                public_gid: Some("9120305042692556702".into()),
                public_size: Some(4096),
                os_list: None,
            }],
        );
        let sc = SteamCmdAppInfo {
            name: Some("Victoria 3".into()),
            list_of_dlc: vec![1340390, 2071471],
            dlc_depots,
            ..Default::default()
        };
        let rejected: HashSet<u32> = [1340390].into_iter().collect();

        let empty_set = HashSet::new();
        let empty_map = HashMap::new();
        let empty_btreeset = BTreeSet::new();
        let empty_lua = DlcLuaState::default();
        // Not in Lua -> rejected unreleased depot DLC stays visible as Unreleased.
        let entries = build_dlc_entries(&CatalogBuildInput {
            base_app_id: 529340,
            steamcmd: Some(&sc),
            store_dlc_ids: &[2071471],
            verified_extra_dlcs: &empty_set,
            rejected_extra_dlcs: &rejected,
            forced_depot_dlcs: &empty_set,
            names: &empty_map,
            images: &empty_map,
            lua_state: &empty_lua,
            local_manifests: &HashSet::new(),
            acf_installed_depots: &empty_set,
            acf_disabled_dlcs: &empty_btreeset,
        });
        let e1340390 = entries
            .iter()
            .find(|e| e.app_id == 1340390)
            .expect("unreleased depot DLC should remain visible");
        assert_eq!(e1340390.status, DlcLocalStatus::Unreleased);
        let e2071471 = entries
            .iter()
            .find(|e| e.app_id == 2071471)
            .expect("store DLC should remain visible");
        assert_eq!(e2071471.status, DlcLocalStatus::Missing);

        // Already in local Lua -> keeps its actionable Lua status so the user can remove it.
        let lua_state = inspect_dlc_lua("addappid(1340390)\n", 529340);
        let entries_with_lua = build_dlc_entries(&CatalogBuildInput {
            base_app_id: 529340,
            steamcmd: Some(&sc),
            store_dlc_ids: &[2071471],
            verified_extra_dlcs: &empty_set,
            rejected_extra_dlcs: &rejected,
            forced_depot_dlcs: &empty_set,
            names: &empty_map,
            images: &empty_map,
            lua_state: &lua_state,
            local_manifests: &HashSet::new(),
            acf_installed_depots: &empty_set,
            acf_disabled_dlcs: &empty_btreeset,
        });
        let e1340390_lua = entries_with_lua
            .iter()
            .find(|e| e.app_id == 1340390)
            .expect("existing Lua DLC must remain visible");
        assert_eq!(e1340390_lua.status, DlcLocalStatus::NeedsManifest);
    }
}
