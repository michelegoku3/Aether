//! DLC catalog discovery (`api.steamcmd.net` + Steam Store `appdetails` +
//! `IStoreBrowseService/GetItems`) and local status projection (Lua +
//! `depotcache` + read-only ACF `InstalledDepots` / `DisabledDLC`).

use crate::dlc::lua_doc::{inspect_dlc_lua, DlcLuaState};
use crate::manifest::pins::DepotManifestPin;
use crate::manifest::resolver::manifest_file_name;
use crate::providers::http;
use crate::steam::acf::SteamAcfEditor;
use crate::steam::api::fetch_app_details;
use crate::steam::compat::SteamCompat;
use crate::steam::store_items;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const STEAMCMD_INFO_URL: &str = "https://api.steamcmd.net/v1/info";
const STEAMCMD_TIMEOUT_SECS: u64 = 12;
const STEAMCMD_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const HAS_DEPOTS_IN_DLC_MAX_PROBES: usize = 64;
const HAS_DEPOTS_IN_DLC_MAX_CONCURRENCY: usize = 6;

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

#[derive(Debug, Clone, Default)]
pub struct RawDepotInfo {
    pub depot_id: u32,
    pub public_gid: Option<String>,
    pub public_size: Option<u64>,
    pub os_list: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SteamCmdAppInfo {
    pub name: Option<String>,
    pub app_type: Option<String>,
    pub release_state: Option<String>,
    pub is_retired: bool,
    pub list_of_dlc: Vec<u32>,
    /// Maps `dlc_app_id` -> depots whose `dlcappid` equals `dlc_app_id` (or
    /// self-depots with a valid public manifest GID).
    pub dlc_depots: HashMap<u32, Vec<RawDepotInfo>>,
    /// Base-game depots (not belonging to any DLC) so we never misclassify them
    /// as DLCs when inspecting an existing full-game `.lua`.
    pub base_depot_ids: HashSet<u32>,
    /// Depots declared directly on this app's own appinfo with a valid public
    /// manifest GID (used when probing a DLC's own appinfo for `HasDepotsInDLC`).
    pub own_depots: Vec<RawDepotInfo>,
    /// True when Steam marks `depots.hasdepotsindlc` or `extended.hasdepotsindlc`.
    pub has_depots_in_dlc: bool,
}

impl SteamCmdAppInfo {
    /// Returns true when this appinfo represents a real released (or retired/delisted)
    /// DLC rather than an unreleased (`prerelease`/`preloadonly`/`unavailable`/`disabled`)
    /// or empty/private placeholder entry.
    pub fn is_released_non_empty_dlc(&self) -> bool {
        let has_name = self.name.as_deref().is_some_and(|n| !n.trim().is_empty());
        if !has_name {
            return false;
        }
        !matches!(
            self.release_state
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("prerelease" | "preloadonly" | "unavailable" | "disabled")
        )
    }

    /// Returns true when SteamCMD reports this app as a standalone Soundtrack (`Music`).
    pub fn is_music(&self) -> bool {
        self.app_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("music"))
    }
}

/// Selects `listofdlc` / `dlc_depots` entries absent from the Steam Store list
/// (and not already present in local Lua) that should be probed via SteamCMD
/// to distinguish legitimately delisted/pre-order DLCs from unreleased or
/// internal test placeholders.
pub fn collect_extra_listofdlc_probe_ids(
    sc: &SteamCmdAppInfo,
    store_set: &HashSet<u32>,
    lua_state: &DlcLuaState,
) -> Vec<u32> {
    let mut seen: HashSet<u32> = HashSet::new();
    let mut result = Vec::new();
    let mut push_if_candidate = |id: u32| {
        if id == 0
            || store_set.contains(&id)
            || lua_state.active_app_ids.contains(&id)
            || lua_state.disabled_app_ids.contains(&id)
            || !seen.insert(id)
        {
            return;
        }
        if result.len() < HAS_DEPOTS_IN_DLC_MAX_PROBES {
            result.push(id);
        }
    };
    for &id in &sc.list_of_dlc {
        push_if_candidate(id);
    }
    let mut depot_dlc_ids: Vec<u32> = sc.dlc_depots.keys().copied().collect();
    depot_dlc_ids.sort_unstable();
    for id in depot_dlc_ids {
        push_if_candidate(id);
    }
    result
}

/// Selects candidate DLC/soundtrack IDs whose own SteamCMD appinfo should be
/// probed for `own_depots`:
/// - All candidates without depots when `has_depots_in_dlc` is set;
/// - Any candidate flagged as `music` (Soundtrack) or absent from `listofdlc`
///   (store-only standalone items like soundtracks), even when `has_depots_in_dlc`
///   is false.
pub fn collect_own_depot_probe_ids(
    sc: &SteamCmdAppInfo,
    dlc_ids: &[u32],
    music_ids: &HashSet<u32>,
) -> Vec<u32> {
    let list_set: HashSet<u32> = sc.list_of_dlc.iter().copied().collect();
    dlc_ids
        .iter()
        .copied()
        .filter(|id| !sc.dlc_depots.contains_key(id))
        .filter(|id| sc.has_depots_in_dlc || music_ids.contains(id) || !list_set.contains(id))
        .take(HAS_DEPOTS_IN_DLC_MAX_PROBES)
        .collect()
}

#[derive(Debug, Clone)]
pub struct DiscoveredDlcCatalog {
    pub base_app_id: u32,
    pub base_name: String,
    pub has_lua: bool,
    pub is_dlc_only_lua: bool,
    pub entries: Vec<DlcCatalogEntry>,
}

fn steamcmd_cache() -> &'static Mutex<HashMap<u32, (SteamCmdAppInfo, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, (SteamCmdAppInfo, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn json_u32(value: &serde_json::Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
}

fn json_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn json_non_empty_str(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn json_truthy(value: &serde_json::Value) -> bool {
    if let Some(b) = value.as_bool() {
        return b;
    }
    if let Some(n) = value.as_u64() {
        return n != 0;
    }
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        return trimmed == "1" || trimmed.eq_ignore_ascii_case("true");
    }
    false
}

/// Pure parser for `https://api.steamcmd.net/v1/info/{app_id}` JSON responses.
pub fn parse_steamcmd_json(
    app_id: u32,
    root: &serde_json::Value,
) -> Result<SteamCmdAppInfo, String> {
    let app_key = app_id.to_string();
    let app_node = root
        .get("data")
        .and_then(|d| d.get(&app_key))
        .ok_or_else(|| format!("SteamCMD response missing data.{app_id}"))?;

    let common = app_node.get("common");
    let mut info = SteamCmdAppInfo {
        name: common
            .and_then(|c| c.get("name"))
            .and_then(json_non_empty_str),
        app_type: common
            .and_then(|c| c.get("type"))
            .and_then(json_non_empty_str)
            .map(|s| s.to_ascii_lowercase()),
        release_state: common
            .and_then(|c| c.get("releasestate"))
            .and_then(json_non_empty_str)
            .map(|s| s.to_ascii_lowercase()),
        is_retired: common
            .and_then(|c| c.get("app_retired_publisher_request"))
            .is_some_and(json_truthy),
        has_depots_in_dlc: app_node
            .get("depots")
            .and_then(|d| d.get("hasdepotsindlc"))
            .is_some_and(json_truthy)
            || app_node
                .get("extended")
                .and_then(|e| e.get("hasdepotsindlc"))
                .is_some_and(json_truthy),
        ..Default::default()
    };

    if let Some(raw_list) = app_node
        .get("extended")
        .and_then(|e| e.get("listofdlc"))
        .and_then(|v| v.as_str())
    {
        let mut seen = HashSet::new();
        for token in raw_list.split(',') {
            if let Ok(id) = token.trim().parse::<u32>() {
                if id > 0 && id != app_id && seen.insert(id) {
                    info.list_of_dlc.push(id);
                }
            }
        }
    }

    let dlc_set: HashSet<u32> = info.list_of_dlc.iter().copied().collect();

    if let Some(depots_obj) = app_node.get("depots").and_then(|d| d.as_object()) {
        for (depot_key, depot_val) in depots_obj {
            let Ok(depot_id) = depot_key.parse::<u32>() else {
                continue;
            };
            let public_node = depot_val.get("manifests").and_then(|m| m.get("public"));
            let public_gid = public_node
                .and_then(|p| {
                    p.get("gid")
                        .and_then(json_non_empty_str)
                        .or_else(|| json_non_empty_str(p))
                })
                .filter(|g| g.parse::<u64>().is_ok_and(|n| n > 0));
            let public_size = public_node
                .and_then(|p| p.get("size"))
                .and_then(json_u64)
                .filter(|&s| s > 0);
            let os_list = depot_val
                .get("config")
                .and_then(|c| c.get("oslist"))
                .and_then(json_non_empty_str);

            let explicit_dlc = depot_val.get("dlcappid").and_then(json_u32);
            let owner_dlc = if let Some(dlc_id) = explicit_dlc {
                (dlc_id != app_id).then_some(dlc_id)
            } else if dlc_set.contains(&depot_id) {
                // Self-depot: only treat as a content depot if it actually has a
                // public manifest GID. Empty self-depots remain entitlement-only.
                public_gid.as_ref().map(|_| depot_id)
            } else {
                None
            };

            if let Some(dlc_id) = owner_dlc {
                info.dlc_depots
                    .entry(dlc_id)
                    .or_default()
                    .push(RawDepotInfo {
                        depot_id,
                        public_gid,
                        public_size,
                        os_list,
                    });
            } else {
                info.base_depot_ids.insert(depot_id);
                if public_gid.is_some() {
                    info.own_depots.push(RawDepotInfo {
                        depot_id,
                        public_gid,
                        public_size,
                        os_list,
                    });
                }
            }
        }
    }

    info.own_depots.sort_by_key(|d| d.depot_id);
    for depots in info.dlc_depots.values_mut() {
        depots.sort_by_key(|d| d.depot_id);
    }

    Ok(info)
}

pub async fn fetch_steamcmd_appinfo(
    app_id: u32,
    force_refresh: bool,
) -> Result<SteamCmdAppInfo, String> {
    if !force_refresh {
        if let Ok(guard) = steamcmd_cache().lock() {
            if let Some((cached, fetched_at)) = guard.get(&app_id) {
                if fetched_at.elapsed() < STEAMCMD_CACHE_TTL {
                    return Ok(cached.clone());
                }
            }
        }
    }

    let client = http::shared_client(STEAMCMD_TIMEOUT_SECS);
    let url = format!("{STEAMCMD_INFO_URL}/{app_id}");
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("SteamCMD request failed for {app_id}: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "SteamCMD returned HTTP {} for {app_id}",
            resp.status()
        ));
    }

    let root: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse SteamCMD JSON for {app_id}: {e}"))?;
    let parsed = parse_steamcmd_json(app_id, &root)?;

    if let Ok(mut guard) = steamcmd_cache().lock() {
        guard.insert(app_id, (parsed.clone(), Instant::now()));
    }
    Ok(parsed)
}

/// Monotonically persists merged DLC-owned depots into the in-memory SteamCMD
/// cache for `base_app_id` so subsequent `apply`/`toggle`/`remove` commands see
/// depots discovered via `HasDepotsInDLC` or standalone `music` probing.
pub fn cache_merged_dlc_depots(base_app_id: u32, merged: &SteamCmdAppInfo) {
    let Ok(mut guard) = steamcmd_cache().lock() else {
        return;
    };
    if let Some((cached, _)) = guard.get_mut(&base_app_id) {
        for (&dlc_id, depots) in &merged.dlc_depots {
            let slot = cached.dlc_depots.entry(dlc_id).or_default();
            for depot in depots {
                if depot.public_gid.is_some()
                    && !cached.base_depot_ids.contains(&depot.depot_id)
                    && !slot.iter().any(|d| d.depot_id == depot.depot_id)
                {
                    slot.push(depot.clone());
                }
            }
            if slot.is_empty() {
                cached.dlc_depots.remove(&dlc_id);
            } else {
                slot.sort_by_key(|d| d.depot_id);
            }
        }
    } else {
        guard.insert(base_app_id, (merged.clone(), Instant::now()));
    }
}

/// Resolves `dlc_id -> Vec<depot_id>` for `target_dlc_ids`, probing individual
/// DLC/soundtrack appinfos for any target missing from the base app's cached
/// depot map (safe across cache TTL expiry and concurrent refreshes).
pub async fn resolve_dlc_depot_map(
    base_app_id: u32,
    target_dlc_ids: &[u32],
) -> (Option<SteamCmdAppInfo>, HashMap<u32, Vec<u32>>) {
    let mut steamcmd = fetch_steamcmd_appinfo(base_app_id, false).await.ok();

    let mut unique_targets: Vec<u32> = Vec::new();
    let mut seen = HashSet::new();
    for &id in target_dlc_ids {
        if id > 0 && id != base_app_id && seen.insert(id) {
            let already_known = steamcmd
                .as_ref()
                .is_some_and(|sc| sc.dlc_depots.contains_key(&id));
            if !already_known {
                unique_targets.push(id);
            }
        }
    }

    let mut fallback_depots: HashMap<u32, Vec<u32>> = HashMap::new();
    if !unique_targets.is_empty() {
        let sem = Arc::new(tokio::sync::Semaphore::new(
            HAS_DEPOTS_IN_DLC_MAX_CONCURRENCY,
        ));
        let mut join_set = tokio::task::JoinSet::new();
        for id in unique_targets
            .into_iter()
            .take(HAS_DEPOTS_IN_DLC_MAX_PROBES)
        {
            let permit_sem = Arc::clone(&sem);
            join_set.spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                let info = fetch_steamcmd_appinfo(id, false).await.ok()?;
                Some((id, info))
            });
        }
        let mut any_merged = false;
        while let Some(Ok(Some((id, dlc_info)))) = join_set.join_next().await {
            if let Some(ref mut sc) = steamcmd {
                if merge_dlc_own_depots(sc, id, &dlc_info) > 0 {
                    any_merged = true;
                }
            } else {
                let ids: Vec<u32> = dlc_info
                    .own_depots
                    .iter()
                    .filter(|d| d.public_gid.is_some() && d.depot_id != base_app_id)
                    .map(|d| d.depot_id)
                    .collect();
                if !ids.is_empty() {
                    fallback_depots.insert(id, ids);
                }
            }
        }
        if any_merged {
            if let Some(ref sc) = steamcmd {
                cache_merged_dlc_depots(base_app_id, sc);
            }
        }
        crate::desk_log_debug!(
            "dlc",
            "Resolve depot map: app={} targets={:?} probed_merged={} fallback_dlcs={}",
            base_app_id,
            target_dlc_ids,
            any_merged,
            fallback_depots.len()
        );
    }

    let mut map: HashMap<u32, Vec<u32>> = steamcmd
        .as_ref()
        .map(|sc| dlc_depot_map_from_steamcmd(sc).into_iter().collect())
        .unwrap_or_default();
    for (dlc_id, depots) in fallback_depots {
        map.entry(dlc_id).or_insert(depots);
    }
    (steamcmd, map)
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

/// Pure catalog assembler combining remote metadata with local Lua, depotcache,
/// and read-only ACF state.
#[allow(clippy::too_many_arguments)]
pub fn build_dlc_entries(
    base_app_id: u32,
    steamcmd: Option<&SteamCmdAppInfo>,
    store_dlc_ids: &[u32],
    verified_extra_dlcs: &HashSet<u32>,
    rejected_extra_dlcs: &HashSet<u32>,
    forced_depot_dlcs: &HashSet<u32>,
    names: &HashMap<u32, String>,
    images: &HashMap<u32, String>,
    lua_state: &DlcLuaState,
    local_manifests: &HashSet<(u32, String)>,
    acf_installed_depots: &HashSet<u32>,
    acf_disabled_dlcs: &BTreeSet<u32>,
) -> Vec<DlcCatalogEntry> {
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
            let Some(stem) = name.strip_suffix(".manifest") else {
                continue;
            };
            let Some((depot_str, gid)) = stem.split_once('_') else {
                continue;
            };
            if let Ok(depot_id) = depot_str.parse::<u32>() {
                if !gid.is_empty() && gid.bytes().all(|b| b.is_ascii_digit()) {
                    set.insert((depot_id, gid.to_string()));
                }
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

    let (store_name, store_dlc_ids, base_image_url) = appdetails_opt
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
        .unwrap_or((None, Vec::new(), None));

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

    // Probe `listofdlc` entries absent from the Store list (e.g. delisted or
    // hidden pre-order DLCs) via SteamCMD so we keep released/retired DLCs and
    // filter out only genuinely unreleased or empty phantom entries.
    let mut verified_extra_dlcs: HashSet<u32> = HashSet::new();
    let mut rejected_extra_dlcs: HashSet<u32> = HashSet::new();
    let mut forced_depot_dlcs: HashSet<u32> = HashSet::new();
    let mut extra_names: HashMap<u32, String> = HashMap::new();
    if !store_dlc_ids.is_empty() {
        let store_set: HashSet<u32> = store_dlc_ids.iter().copied().collect();
        let extra_candidates: Vec<u32> = steamcmd
            .as_ref()
            .map(|sc| collect_extra_listofdlc_probe_ids(sc, &store_set, &lua_state))
            .unwrap_or_default();

        if !extra_candidates.is_empty() {
            let candidate_count = extra_candidates.len();
            let sem = Arc::new(tokio::sync::Semaphore::new(
                HAS_DEPOTS_IN_DLC_MAX_CONCURRENCY,
            ));
            let mut join_set = tokio::task::JoinSet::new();
            for id in extra_candidates {
                let permit_sem = Arc::clone(&sem);
                join_set.spawn(async move {
                    let _permit = permit_sem.acquire_owned().await.ok()?;
                    let info = fetch_steamcmd_appinfo(id, force_refresh).await.ok()?;
                    Some((id, info))
                });
            }
            let mut kept_count = 0usize;
            let mut filtered_count = 0usize;
            while let Some(Ok(Some((id, dlc_info)))) = join_set.join_next().await {
                if dlc_info.is_released_non_empty_dlc() {
                    kept_count += 1;
                    verified_extra_dlcs.insert(id);
                    if dlc_info.is_music() {
                        forced_depot_dlcs.insert(id);
                    }
                    if let Some(n) = dlc_info.name.as_ref().filter(|s| !s.trim().is_empty()) {
                        extra_names.insert(id, n.clone());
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
                    rejected_extra_dlcs.insert(id);
                    if let Some(n) = dlc_info.name.as_ref().filter(|s| !s.trim().is_empty()) {
                        extra_names.insert(id, n.clone());
                    }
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
            let mut rejected_sorted: Vec<u32> = rejected_extra_dlcs.iter().copied().collect();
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
        }
    }

    // Collect candidate IDs first so we can batch-fetch names & covers in one
    // `IStoreBrowseService/GetItems/v1` call.
    let pre_entries = build_dlc_entries(
        base_app_id,
        steamcmd.as_ref(),
        &store_dlc_ids,
        &verified_extra_dlcs,
        &rejected_extra_dlcs,
        &forced_depot_dlcs,
        &HashMap::new(),
        &HashMap::new(),
        &lua_state,
        &local_manifests,
        &acf_installed_depots,
        &acf_disabled_dlcs,
    );
    let dlc_ids: Vec<u32> = pre_entries.iter().map(|e| e.app_id).collect();

    let mut names: HashMap<u32, String> = extra_names;
    let mut images: HashMap<u32, String> = HashMap::new();
    if !dlc_ids.is_empty() {
        let metas = store_items::fetch_store_items_for_country(dlc_ids.clone(), "US").await;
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
            let probe_ids = collect_own_depot_probe_ids(sc, &dlc_ids, &forced_depot_dlcs);
            if !probe_ids.is_empty() {
                let probed_count = probe_ids.len();
                let sem = Arc::new(tokio::sync::Semaphore::new(
                    HAS_DEPOTS_IN_DLC_MAX_CONCURRENCY,
                ));
                let mut join_set = tokio::task::JoinSet::new();
                for id in probe_ids {
                    let permit_sem = Arc::clone(&sem);
                    join_set.spawn(async move {
                        let _permit = permit_sem.acquire_owned().await.ok()?;
                        let info = fetch_steamcmd_appinfo(id, force_refresh).await.ok()?;
                        Some((id, info))
                    });
                }
                let mut merged_depots_total = 0usize;
                let mut merged_dlcs = 0usize;
                while let Some(Ok(Some((id, dlc_info)))) = join_set.join_next().await {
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
        if let Some(ref fallback_img) = base_image_url {
            for &id in &dlc_ids {
                images.entry(id).or_insert_with(|| fallback_img.clone());
            }
        }
        let unnamed: Vec<u32> = dlc_ids
            .iter()
            .copied()
            .filter(|id| !names.contains_key(id))
            .take(8)
            .collect();
        if !unnamed.is_empty() {
            let mut join_set = tokio::task::JoinSet::new();
            for id in unnamed {
                join_set.spawn(async move { (id, fetch_steamcmd_appinfo(id, false).await.ok()) });
            }
            while let Some(Ok((id, info))) = join_set.join_next().await {
                if let Some(n) = info.and_then(|i| i.name).filter(|s| !s.trim().is_empty()) {
                    names.insert(id, n);
                }
            }
        }
    }

    if let Some(ref sc) = steamcmd {
        if !sc.dlc_depots.is_empty() {
            cache_merged_dlc_depots(base_app_id, sc);
        }
    }

    let entries = build_dlc_entries(
        base_app_id,
        steamcmd.as_ref(),
        &store_dlc_ids,
        &verified_extra_dlcs,
        &rejected_extra_dlcs,
        &forced_depot_dlcs,
        &names,
        &images,
        &lua_state,
        &local_manifests,
        &acf_installed_depots,
        &acf_disabled_dlcs,
    );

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
        forced_depot_dlcs.len(),
        has_lua,
        lua_state.is_dlc_only
    );

    let base_name = store_name
        .or_else(|| steamcmd.as_ref().and_then(|s| s.name.clone()))
        .unwrap_or_else(|| fallback_base_name.to_string());

    Ok(DiscoveredDlcCatalog {
        base_app_id,
        base_name,
        has_lua,
        is_dlc_only_lua: lua_state.is_dlc_only,
        entries,
    })
}

/// Merges depots declared on a DLC's own appinfo (`HasDepotsInDLC`) into the
/// base game's `dlc_depots` map, skipping duplicates and base-game depots.
pub fn merge_dlc_own_depots(
    base_info: &mut SteamCmdAppInfo,
    dlc_id: u32,
    dlc_info: &SteamCmdAppInfo,
) -> usize {
    let existing: HashSet<u32> = base_info
        .dlc_depots
        .get(&dlc_id)
        .map(|depots| depots.iter().map(|d| d.depot_id).collect())
        .unwrap_or_default();

    let mut added = 0usize;
    let entry = base_info.dlc_depots.entry(dlc_id).or_default();
    for depot in &dlc_info.own_depots {
        if depot.public_gid.is_none()
            || base_info.base_depot_ids.contains(&depot.depot_id)
            || existing.contains(&depot.depot_id)
            || entry.iter().any(|d| d.depot_id == depot.depot_id)
        {
            continue;
        }
        entry.push(depot.clone());
        added += 1;
    }
    if entry.is_empty() {
        base_info.dlc_depots.remove(&dlc_id);
    } else {
        entry.sort_by_key(|d| d.depot_id);
    }
    added
}

/// Convenience helper returning `dlc_id -> Vec<depot_id>` from a catalog.
pub fn dlc_depot_map_from_steamcmd(info: &SteamCmdAppInfo) -> BTreeMap<u32, Vec<u32>> {
    info.dlc_depots
        .iter()
        .map(|(&dlc_id, depots)| {
            let ids: Vec<u32> = depots
                .iter()
                .filter(|d| d.public_gid.is_some())
                .map(|d| d.depot_id)
                .collect();
            (dlc_id, ids)
        })
        .filter(|(_, ids)| !ids.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_steamcmd_distinguishes_depot_dlc_and_ignores_empty_self_depot() {
        let payload = json!({
            "data": {
                "1000": {
                    "common": { "name": "Test Game" },
                    "extended": { "listofdlc": "2001,2002,2003" },
                    "depots": {
                        "1001": { "manifests": { "public": { "gid": "111", "size": "5000" } } },
                        "2001": { "config": { "oslist": "windows" } },
                        "2002": {
                            "dlcappid": "2002",
                            "config": { "oslist": "windows" },
                            "manifests": { "public": { "gid": "222", "size": "2048" } }
                        },
                        "2099": {
                            "dlcappid": "2002",
                            "config": { "oslist": "linux" },
                            "manifests": { "public": { "gid": "333", "size": "9999" } }
                        }
                    }
                }
            }
        });

        let parsed = parse_steamcmd_json(1000, &payload).expect("valid json");
        assert_eq!(parsed.name.as_deref(), Some("Test Game"));
        assert_eq!(parsed.list_of_dlc, vec![2001, 2002, 2003]);
        assert!(parsed.base_depot_ids.contains(&1001));
        // 2001 is an empty self-depot with no public manifest -> not in dlc_depots
        assert!(!parsed.dlc_depots.contains_key(&2001));
        assert_eq!(parsed.dlc_depots.get(&2002).map(Vec::len), Some(2));
    }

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
        let entries = build_dlc_entries(
            1000,
            Some(&sc),
            &[2001, 2002, 2003],
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
            &lua_state,
            &local_manifests,
            &HashSet::new(),
            &BTreeSet::new(),
        );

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
    fn parse_steamcmd_reads_has_depots_in_dlc_and_own_depots() {
        let base_payload = json!({
            "data": {
                "1000": {
                    "common": { "name": "Base Game" },
                    "extended": { "listofdlc": "2005" },
                    "depots": {
                        "hasdepotsindlc": "1",
                        "1001": { "manifests": { "public": { "gid": "111", "size": "5000" } } }
                    }
                }
            }
        });
        let base = parse_steamcmd_json(1000, &base_payload).expect("valid base json");
        assert!(base.has_depots_in_dlc);
        assert_eq!(base.own_depots.len(), 1);
        assert_eq!(base.own_depots[0].depot_id, 1001);

        let dlc_payload = json!({
            "data": {
                "2005": {
                    "common": { "name": "Expansion DLC" },
                    "depots": {
                        "2005": {
                            "config": { "oslist": "windows" },
                            "manifests": { "public": { "gid": "555", "size": "4096" } }
                        },
                        "20051": {
                            "dlcappid": "2005",
                            "config": { "oslist": "windows" },
                            "manifests": { "public": { "gid": "556", "size": "1024" } }
                        },
                        "20052": {
                            "config": { "oslist": "windows" }
                        }
                    }
                }
            }
        });
        let dlc = parse_steamcmd_json(2005, &dlc_payload).expect("valid dlc json");
        assert_eq!(dlc.own_depots.len(), 2);
        assert_eq!(dlc.own_depots[0].depot_id, 2005);
        assert_eq!(dlc.own_depots[1].depot_id, 20051);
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

        let entries = build_dlc_entries(
            1000,
            Some(&base),
            &[2005],
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
            &DlcLuaState::default(),
            &HashSet::new(),
            &HashSet::new(),
            &BTreeSet::new(),
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, DlcKind::Depot);
        assert_eq!(entries[0].size_bytes, Some(4096));
    }

    #[test]
    fn parse_steamcmd_accepts_depotless_dlc_appinfo() {
        let payload = json!({
            "data": {
                "3001": {
                    "common": { "name": "Cosmetic Pass", "type": "DLC" }
                }
            }
        });
        let parsed = parse_steamcmd_json(3001, &payload).expect("depotless dlc json should parse");
        assert_eq!(parsed.name.as_deref(), Some("Cosmetic Pass"));
        assert!(parsed.own_depots.is_empty());
        assert!(!parsed.has_depots_in_dlc);
    }

    #[test]
    fn parse_steamcmd_classifies_released_delisted_vs_unreleased_and_empty_dlcs() {
        let delisted = parse_steamcmd_json(
            1844910,
            &json!({
                "data": {
                    "1844910": {
                        "common": {
                            "name": "Ready or Not: Supporter Edition",
                            "type": "DLC",
                            "releasestate": "released",
                            "app_retired_publisher_request": "1"
                        }
                    }
                }
            }),
        )
        .expect("delisted dlc");
        assert_eq!(delisted.app_type.as_deref(), Some("dlc"));
        assert_eq!(delisted.release_state.as_deref(), Some("released"));
        assert!(delisted.is_retired);
        assert!(delisted.is_released_non_empty_dlc());

        let prerelease = parse_steamcmd_json(
            9999001,
            &json!({
                "data": {
                    "9999001": {
                        "common": {
                            "name": "Upcoming Expansion",
                            "type": "DLC",
                            "releasestate": "prerelease"
                        }
                    }
                }
            }),
        )
        .expect("prerelease dlc");
        assert!(!prerelease.is_released_non_empty_dlc());

        let empty_phantom = parse_steamcmd_json(
            9999002,
            &json!({
                "data": {
                    "9999002": {
                        "_missing_token": true
                    }
                }
            }),
        )
        .expect("empty phantom");
        assert!(!empty_phantom.is_released_non_empty_dlc());

        let hidden_no_state = parse_steamcmd_json(
            9999003,
            &json!({
                "data": {
                    "9999003": {
                        "common": {
                            "name": "Pre-Order Bonus",
                            "type": "DLC"
                        }
                    }
                }
            }),
        )
        .expect("hidden dlc without releasestate");
        assert!(hidden_no_state.is_released_non_empty_dlc());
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

        let entries = build_dlc_entries(
            1144200,
            Some(&sc),
            &[3015760],
            &verified_extra,
            &HashSet::new(),
            &HashSet::new(),
            &names,
            &HashMap::new(),
            &DlcLuaState::default(),
            &HashSet::new(),
            &HashSet::new(),
            &BTreeSet::new(),
        );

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
        let entries = build_dlc_entries(
            1052990,
            Some(&base),
            &[1403070, 1476780],
            &HashSet::new(),
            &HashSet::new(),
            &forced_depot,
            &HashMap::new(),
            &HashMap::new(),
            &lua_state,
            &HashSet::new(),
            &HashSet::new(),
            &BTreeSet::new(),
        );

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
    fn collect_own_depot_probe_ids_selects_music_and_store_only_without_hasdepotsindlc() {
        let base = SteamCmdAppInfo {
            name: Some("Ready or Not".into()),
            list_of_dlc: vec![3015760, 3174120],
            has_depots_in_dlc: false,
            ..Default::default()
        };
        let dlc_ids = vec![3015760, 3174120, 3089910];
        let music_ids: HashSet<u32> = [3089910].into_iter().collect();

        let to_probe = collect_own_depot_probe_ids(&base, &dlc_ids, &music_ids);
        assert_eq!(to_probe, vec![3089910]);

        // Even if GetItems missed `music`, store-only IDs absent from `listofdlc` are probed.
        let to_probe_fallback = collect_own_depot_probe_ids(&base, &dlc_ids, &HashSet::new());
        assert_eq!(to_probe_fallback, vec![3089910]);
    }

    #[test]
    fn cache_merged_dlc_depots_persists_own_depots_for_subsequent_cache_reads() {
        let base_id = 99_991_052;
        let mut raw_base = SteamCmdAppInfo {
            name: Some("Cache Test Base".into()),
            ..Default::default()
        };
        if let Ok(mut guard) = steamcmd_cache().lock() {
            guard.insert(base_id, (raw_base.clone(), Instant::now()));
        }

        let ost = SteamCmdAppInfo {
            name: Some("Cache Test OST".into()),
            app_type: Some("music".into()),
            own_depots: vec![RawDepotInfo {
                depot_id: 1403071,
                public_gid: Some("8719023380982046788".into()),
                public_size: Some(88_384_447),
                os_list: None,
            }],
            ..Default::default()
        };
        assert_eq!(merge_dlc_own_depots(&mut raw_base, 1403070, &ost), 1);
        cache_merged_dlc_depots(base_id, &raw_base);

        let cached = steamcmd_cache()
            .lock()
            .unwrap()
            .get(&base_id)
            .map(|(info, _)| info.clone())
            .expect("cached entry");
        let map = dlc_depot_map_from_steamcmd(&cached);
        assert_eq!(map.get(&1403070), Some(&vec![1403071]));

        if let Ok(mut guard) = steamcmd_cache().lock() {
            guard.remove(&base_id);
        }
    }

    #[test]
    fn collect_extra_listofdlc_probe_ids_includes_non_store_depot_dlcs() {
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
            4318640,
            vec![RawDepotInfo {
                depot_id: 4318640,
                public_gid: Some("9999999999".into()),
                public_size: Some(2048),
                os_list: None,
            }],
        );
        let sc = SteamCmdAppInfo {
            name: Some("Victoria 3".into()),
            list_of_dlc: vec![2071471, 1340390, 3596990],
            dlc_depots,
            ..Default::default()
        };
        let store_set: HashSet<u32> = [2071471].into_iter().collect();
        let probes = collect_extra_listofdlc_probe_ids(&sc, &store_set, &DlcLuaState::default());
        assert!(
            probes.contains(&1340390),
            "non-store depot DLC must be probed"
        );
        assert!(
            probes.contains(&4318640),
            "depot-only non-store DLC must be probed"
        );
        assert!(
            probes.contains(&3596990),
            "non-store entitlement DLC must be probed"
        );
        assert!(
            !probes.contains(&2071471),
            "store DLC should not be re-probed"
        );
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

        // Not in Lua -> rejected unreleased depot DLC stays visible as Unreleased.
        let entries = build_dlc_entries(
            529340,
            Some(&sc),
            &[2071471],
            &HashSet::new(),
            &rejected,
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
            &DlcLuaState::default(),
            &HashSet::new(),
            &HashSet::new(),
            &BTreeSet::new(),
        );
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
        let entries_with_lua = build_dlc_entries(
            529340,
            Some(&sc),
            &[2071471],
            &HashSet::new(),
            &rejected,
            &HashSet::new(),
            &HashMap::new(),
            &HashMap::new(),
            &lua_state,
            &HashSet::new(),
            &HashSet::new(),
            &BTreeSet::new(),
        );
        let e1340390_lua = entries_with_lua
            .iter()
            .find(|e| e.app_id == 1340390)
            .expect("existing Lua DLC must remain visible");
        assert_eq!(e1340390_lua.status, DlcLocalStatus::NeedsManifest);
    }
}
