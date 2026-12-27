//! SteamCMD appinfo parser, in-memory TTL cache, and bounded-concurrency DLC
//! depot probing (`api.steamcmd.net/v1/info`).

use crate::dlc::lua_doc::DlcLuaState;
use crate::providers::http;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const STEAMCMD_INFO_URL: &str = "https://api.steamcmd.net/v1/info";
pub(super) const STEAMCMD_TIMEOUT_SECS: u64 = 12;
const STEAMCMD_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const HAS_DEPOTS_IN_DLC_MAX_PROBES: usize = 64;
const HAS_DEPOTS_IN_DLC_MAX_CONCURRENCY: usize = 6;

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

fn steamcmd_cache() -> &'static Mutex<HashMap<u32, (SteamCmdAppInfo, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, (SteamCmdAppInfo, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn json_u32(value: &serde_json::Value) -> Option<u32> {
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

pub(super) fn json_non_empty_str(value: &serde_json::Value) -> Option<String> {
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

/// Probes a bounded batch of SteamCMD appinfos concurrently, dropping entries
/// whose fetch fails.
pub(super) async fn probe_steamcmd_batch(
    ids: Vec<u32>,
    force_refresh: bool,
) -> Vec<(u32, SteamCmdAppInfo)> {
    if ids.is_empty() {
        return Vec::new();
    }
    let sem = Arc::new(tokio::sync::Semaphore::new(
        HAS_DEPOTS_IN_DLC_MAX_CONCURRENCY,
    ));
    let mut join_set = tokio::task::JoinSet::new();
    for id in ids {
        let permit_sem = Arc::clone(&sem);
        join_set.spawn(async move {
            let _permit = permit_sem.acquire_owned().await.ok()?;
            let info = fetch_steamcmd_appinfo(id, force_refresh).await.ok()?;
            Some((id, info))
        });
    }
    let mut results = Vec::new();
    while let Some(Ok(Some(item))) = join_set.join_next().await {
        results.push(item);
    }
    results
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
        let probe_ids: Vec<u32> = unique_targets
            .into_iter()
            .take(HAS_DEPOTS_IN_DLC_MAX_PROBES)
            .collect();
        let mut any_merged = false;
        for (id, dlc_info) in probe_steamcmd_batch(probe_ids, false).await {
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
}
