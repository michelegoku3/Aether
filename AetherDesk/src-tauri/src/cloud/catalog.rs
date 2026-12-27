//! Managed game catalog assembly and save-path override helpers for Cloud Saves.

use crate::cloud::archive::read_local_save_info;
use crate::cloud::engine::dir_has_files;
use crate::cloud::save_paths::{
    is_synthetic_custom_game_name, normalize_custom_paths, resolve_save_target_fast, WindowsPathEnv,
};
use crate::cloud::state::{AppCloudState, CloudConflictInfo};
use crate::cloud::types::{CloudSyncDirection, SavePathSource};
use crate::steam::appinfo::read_apps_ufs_configs;
use crate::steam::library::{SteamInstallEntry, SteamLibraryScanner};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn resolve_active_account_id(steam_root: &Path) -> Option<u32> {
    let steam64_str = crate::steam::loginusers::detect_active_steam_id(steam_root)
        .map(|(id, _)| id)
        .or_else(|| {
            crate::steam::loginusers::read_accounts(steam_root)
                .into_iter()
                .next()
                .map(|a| a.steam_id)
        })?;
    let steam64 = steam64_str.parse::<u64>().ok()?;
    crate::steam::loginusers::account_id_from_steam_id64(steam64)
}

pub(crate) fn resolve_game_install_dir(
    install_proj: &BTreeMap<u32, SteamInstallEntry>,
    app_id: u32,
) -> Option<PathBuf> {
    install_proj
        .get(&app_id)
        .filter(|e| !e.library_path.is_empty() && !e.install_dir.is_empty())
        .map(|e| {
            PathBuf::from(&e.library_path)
                .join("steamapps")
                .join("common")
                .join(&e.install_dir)
        })
}

/// Catalog entry returned by `cloud_list_backup_games` for the Backup view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupGameEntry {
    pub app_id: u32,
    pub name: String,
    pub save_source: SavePathSource,
    pub resolved_paths: Vec<String>,
    pub custom_save_paths: Vec<String>,
    pub ludusavi_game_name: Option<String>,
    pub last_synced_at: Option<u64>,
    pub last_direction: Option<CloudSyncDirection>,
    pub pending_conflict: Option<CloudConflictInfo>,
    pub has_local_lua: bool,
    pub has_local_achievements: bool,
    pub local_backup_bytes: Option<u64>,
    pub local_backup_updated_at: Option<u64>,
    pub image_url: Option<String>,
    pub excluded: bool,
}

fn read_lua_comment_title(lua_path: &Path) -> Option<String> {
    let raw = fs::read_to_string(lua_path).ok()?;
    let first = raw.lines().next()?.trim();
    let rest = first.strip_prefix("--")?.trim();
    if rest.is_empty() || rest.len() > 120 {
        return None;
    }
    Some(rest.to_string())
}

pub(crate) fn has_local_lua_for_app(steam_root: &Path, data_root: &Path, app_id: u32) -> bool {
    let lua_path = steam_root
        .join("config")
        .join("stplug-in")
        .join(format!("{app_id}.lua"));
    let backup_lua_path = data_root
        .join("backup")
        .join(app_id.to_string())
        .join("lua")
        .join(format!("{app_id}.lua"));
    lua_path.is_file() || backup_lua_path.is_file()
}

pub(crate) fn resolve_display_game_name(
    steam_root: &Path,
    app_id: u32,
    ufs_name: Option<&str>,
    ludusavi_name: Option<&str>,
) -> Option<String> {
    ufs_name
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            ludusavi_name
                .filter(|s| !s.trim().is_empty() && !is_synthetic_custom_game_name(s))
                .map(str::to_string)
        })
        .or_else(|| {
            let lua_path = steam_root
                .join("config")
                .join("stplug-in")
                .join(format!("{app_id}.lua"));
            read_lua_comment_title(&lua_path)
        })
}

pub(crate) fn build_backup_game_entries(
    steam_root: &Path,
    data_root: &Path,
    sync_state: &crate::cloud::state::CloudSyncState,
) -> Vec<BackupGameEntry> {
    let plugin_dir = steam_root.join("config").join("stplug-in");
    let mut id_set: BTreeSet<u32> = BTreeSet::new();

    if let Ok(entries) = fs::read_dir(&plugin_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lua"))
            {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(id) = stem.parse::<u32>() {
                        if id > 0 {
                            id_set.insert(id);
                        }
                    }
                }
            }
        }
    }
    for &app_id in sync_state.apps.keys() {
        if app_id > 0 {
            id_set.insert(app_id);
        }
    }

    if id_set.is_empty() {
        return Vec::new();
    }

    let app_ids: Vec<u32> = id_set.into_iter().collect();
    let ufs_configs = read_apps_ufs_configs(steam_root, &app_ids);
    let install_proj = SteamLibraryScanner::new(steam_root).install_projection();
    let account_id = resolve_active_account_id(steam_root);
    let account_str = account_id.map(|id| id.to_string());
    let cache_dir = data_root.join("cache");
    let name_resolver = crate::steam::app_names::SteamAppNameResolver::new(&cache_dir);
    let cached_heroes = name_resolver.cached_hero_image_urls(app_ids.clone());
    let cached_images = name_resolver.cached_image_urls(app_ids.clone());
    let game_info_cache = crate::game_info::cache::GameInfoCache::new(
        &cache_dir,
        env!("CARGO_PKG_VERSION").to_string(),
    );

    let mut entries = Vec::with_capacity(app_ids.len());
    for app_id in app_ids {
        let app_state = sync_state.apps.get(&app_id);
        let ufs_cfg = ufs_configs.get(&app_id);
        let custom_paths = app_state
            .map(|s| s.custom_save_paths.clone())
            .unwrap_or_default();
        let cached_ludusavi = app_state.and_then(|s| s.ludusavi_game_name.as_deref());
        let path_env = WindowsPathEnv::from_system(
            steam_root,
            account_str.clone(),
            resolve_game_install_dir(&install_proj, app_id),
        );
        let target =
            resolve_save_target_fast(app_id, &custom_paths, cached_ludusavi, ufs_cfg, &path_env);

        let lua_path = plugin_dir.join(format!("{app_id}.lua"));
        let backup_lua_path = data_root
            .join("backup")
            .join(app_id.to_string())
            .join("lua")
            .join(format!("{app_id}.lua"));
        let has_local_lua = lua_path.is_file() || backup_lua_path.is_file();
        let has_local_achievements = dir_has_files(
            &data_root
                .join("backup")
                .join(app_id.to_string())
                .join("achievements"),
        );

        let name = ufs_cfg
            .and_then(|c| c.name.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                cached_ludusavi
                    .filter(|s| !s.trim().is_empty() && !is_synthetic_custom_game_name(s))
                    .map(str::to_string)
            })
            .or_else(|| read_lua_comment_title(&lua_path))
            .unwrap_or_else(|| format!("App {app_id}"));

        let local_save_info = read_local_save_info(&data_root.join("backup"), app_id);
        let image_url = cached_heroes
            .get(&app_id)
            .cloned()
            .or_else(|| cached_images.get(&app_id).cloned())
            .or_else(|| game_info_cache.get(app_id).and_then(|info| info.image_url))
            .filter(|url| !url.trim().is_empty());

        entries.push(BackupGameEntry {
            app_id,
            name,
            save_source: target.source,
            resolved_paths: target.custom_files,
            custom_save_paths: custom_paths,
            ludusavi_game_name: app_state.and_then(|s| s.ludusavi_game_name.clone()),
            last_synced_at: app_state.and_then(|s| s.last_synced_at),
            last_direction: app_state.and_then(|s| s.last_direction),
            pending_conflict: app_state.and_then(|s| s.pending_conflict.clone()),
            has_local_lua,
            has_local_achievements,
            local_backup_bytes: local_save_info.as_ref().map(|info| info.archive_bytes),
            local_backup_updated_at: local_save_info.as_ref().map(|info| info.updated_at),
            image_url,
            excluded: app_state.is_some_and(|s| s.excluded),
        });
    }

    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
    entries
}

pub(crate) fn set_custom_save_paths_in_state(
    state: &mut crate::cloud::state::CloudSyncState,
    app_id: u32,
    raw_paths: &[String],
) -> Vec<String> {
    let normalized = normalize_custom_paths(raw_paths);
    let entry = state.apps.entry(app_id).or_insert_with(|| AppCloudState {
        app_id,
        ..Default::default()
    });
    entry.custom_save_paths = normalized.clone();
    if normalized.is_empty() {
        if entry.save_source == Some(SavePathSource::Custom) {
            entry.save_source = None;
        }
    } else {
        entry.save_source = Some(SavePathSource::Custom);
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::state::CloudSyncState;
    use tempfile::TempDir;

    #[test]
    fn set_custom_save_paths_deduplicates_normalizes_and_resets_source_on_clear() {
        let mut state = CloudSyncState::default();

        let saved = set_custom_save_paths_in_state(
            &mut state,
            3618390,
            &[
                r"  C:\Users\Alice\Saves\  ".to_string(),
                r"c:/users/alice/saves".to_string(),
                "".to_string(),
                r"D:\Extra\Slots".to_string(),
            ],
        );
        assert_eq!(saved, vec!["C:/Users/Alice/Saves", "D:/Extra/Slots"]);
        assert_eq!(
            state.apps[&3618390].save_source,
            Some(SavePathSource::Custom)
        );

        // Clearing custom paths returns save_source to None so automatic fallback resumes.
        let cleared = set_custom_save_paths_in_state(&mut state, 3618390, &[]);
        assert!(cleared.is_empty());
        assert_eq!(state.apps[&3618390].save_source, None);
    }

    #[test]
    fn build_backup_game_entries_combines_lua_and_state_and_sorts_by_name() {
        let steam = TempDir::new().unwrap();
        let data = TempDir::new().unwrap();
        let plugin_dir = steam.path().join("config").join("stplug-in");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("3618390.lua"),
            "-- Gamblers Table\naddappid(3618390)\n",
        )
        .unwrap();
        fs::write(plugin_dir.join("620.lua"), "addappid(620)\n").unwrap();

        let ach_dir = data.path().join("backup").join("620").join("achievements");
        fs::create_dir_all(&ach_dir).unwrap();
        fs::write(ach_dir.join("620.json"), b"{}").unwrap();

        let mut state = CloudSyncState::default();
        state.apps.insert(
            620,
            AppCloudState {
                app_id: 620,
                ludusavi_game_name: Some("Portal 2".to_string()),
                last_synced_at: Some(1_700_000_000),
                last_direction: Some(CloudSyncDirection::Backup),
                ..Default::default()
            },
        );
        set_custom_save_paths_in_state(
            &mut state,
            3618390,
            &[r"C:\Users\Alice\AppData\LocalLow\Studio\Gamblers Table".to_string()],
        );

        let entries = build_backup_game_entries(steam.path(), data.path(), &state);
        assert_eq!(entries.len(), 2);

        // Sorted alphabetically: "Gamblers Table" before "Portal 2".
        assert_eq!(entries[0].app_id, 3618390);
        assert_eq!(entries[0].name, "Gamblers Table");
        assert_eq!(entries[0].save_source, SavePathSource::Custom);
        assert_eq!(
            entries[0].custom_save_paths,
            vec!["C:/Users/Alice/AppData/LocalLow/Studio/Gamblers Table"]
        );
        assert!(entries[0].has_local_lua);
        assert!(!entries[0].has_local_achievements);

        assert_eq!(entries[1].app_id, 620);
        assert_eq!(entries[1].name, "Portal 2");
        assert_eq!(entries[1].save_source, SavePathSource::Ludusavi);
        assert_eq!(entries[1].last_synced_at, Some(1_700_000_000));
        assert!(entries[1].has_local_lua);
        assert!(entries[1].has_local_achievements);
    }
}
