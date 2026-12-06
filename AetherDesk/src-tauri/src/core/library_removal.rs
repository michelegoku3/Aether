//! Removing a game's Lua from the Library.
//!
//! The Lua in `config\stplug-in` is AetherDLL's ownership/depot trigger; the
//! `appmanifest` is Steam's install record. A game can be fully installed and
//! still lose its Lua on request — that is how a legitimate owner who used the
//! Lua for DLC goes back to vanilla. The only install state that must refuse is
//! Steam actively writing the appmanifest, because the removal would race it.

use crate::core::backup::GameBackup;
use crate::core::retired_depot_keys::{
    default_store_path, extract_depot_keys_from_lua, persist_retired_depot_keys_at,
};
use crate::core::state_io;
use crate::steam::acf::SteamAcfEditor;
use crate::steam::compat::SteamCompat;
use crate::steam::library::SteamLibraryScanner;
use std::fs;
use std::path::Path;

/// What one removal actually did, for the command's message and log line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LuaRemovalReport {
    /// `<app_id>.lua` existed and was deleted.
    pub lua_removed: bool,
    /// A stale `<app_id>.lua.bak` was deleted alongside it.
    pub backup_removed: bool,
    /// The deleted Lua was archived into the game's backup history.
    pub archived: bool,
    /// Depot decryption keys persisted to `retired_depot_keys.json` so Steam
    /// can decrypt local manifests during `Reconfiguring` teardown.
    pub retired_keys_persisted: usize,
    /// Missing `InstalledDepots` manifests restored from local backup into
    /// `Steam\depotcache` before removing the Lua.
    pub manifests_restored: usize,
}

/// Deletes a game's Lua from `stplug-in`, archiving it first when possible.
///
/// Installed games are allowed on purpose: the content stays on disk and Steam
/// keeps its own record, while the Lua stops advertising the game's depots and
/// ownership. Before deleting the Lua of an installed game, its depot
/// decryption keys are persisted to `retired_depot_keys.json` and any missing
/// `InstalledDepots` manifests are restored from local backup so Steam's
/// `Reconfiguring` teardown succeeds instead of looping on "Content still
/// encrypted".
pub fn remove_lua_from_library(
    steam_path: &str,
    app_id: u32,
    backup: Option<&GameBackup>,
) -> Result<LuaRemovalReport, String> {
    let store_path = default_store_path();
    remove_lua_from_library_with_state_path(steam_path, app_id, backup, &store_path)
}

pub(crate) fn remove_lua_from_library_with_state_path(
    steam_path: &str,
    app_id: u32,
    backup: Option<&GameBackup>,
    retired_keys_path: &Path,
) -> Result<LuaRemovalReport, String> {
    let scanner = SteamLibraryScanner::new(steam_path.to_string());
    let projection = scanner.install_projection();
    let install_entry = projection.get(&app_id);
    if install_entry.is_some_and(|entry| entry.installing) {
        crate::desk_log_warn!(
            "library",
            "Refusing to remove the Lua for {}: Steam is still writing the appmanifest",
            crate::core::logger::format_appid(app_id)
        );
        return Err(format!(
            "Steam is still writing App ID {}. Wait for the download to finish, then remove its Lua.",
            app_id
        ));
    }

    let compat = SteamCompat::new(steam_path);
    let plugin_dir = compat.get_plugin_dir();
    let lua_path = plugin_dir.join(format!("{app_id}.lua"));
    let backup_path = plugin_dir.join(format!("{app_id}.lua.bak"));

    let mut report = LuaRemovalReport::default();
    if lua_path.exists() {
        // Read before deleting: the archive is the only copy of a Lua that was
        // dropped into stplug-in by hand, outside every install pipeline, and
        // installed games also need their depot keys persisted for teardown.
        let bytes = match fs::read(&lua_path) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                crate::desk_log_warn!(
                    "library",
                    "Could not read {} before removal: {}",
                    lua_path.display(),
                    error
                );
                None
            }
        };
        if let (Some(bytes), Some(backup)) = (bytes.as_deref(), backup) {
            match backup.store_history_version(app_id, bytes) {
                Ok(wrote) => {
                    report.archived = wrote;
                    crate::desk_log_info!(
                        "library",
                        "Archived the Lua of {} before removal (new history entry: {})",
                        crate::core::logger::format_appid(app_id),
                        wrote
                    );
                }
                Err(error) => crate::desk_log_warn!(
                    "library",
                    "Could not archive the Lua of {} before removal: {}",
                    crate::core::logger::format_appid(app_id),
                    error
                ),
            }
        }

        // Persist retired depot keys and restore any missing local manifests
        // BEFORE deleting the Lua so both Steam-running (DirWatch) and
        // Steam-stopped removals have everything ready for Reconfiguring.
        if let Some(entry) = install_entry {
            if let Some(bytes) = bytes.as_deref() {
                let lua_text = String::from_utf8_lossy(bytes);
                let depot_keys = extract_depot_keys_from_lua(&lua_text);
                if !depot_keys.is_empty() {
                    match persist_retired_depot_keys_at(retired_keys_path, &depot_keys) {
                        Ok(persisted) => {
                            report.retired_keys_persisted = persisted;
                            crate::desk_log_info!(
                                "library",
                                "Persisted {} retired depot key(s) for {} before Lua removal (extracted={})",
                                persisted,
                                crate::core::logger::format_appid(app_id),
                                depot_keys.len()
                            );
                        }
                        Err(error) => crate::desk_log_warn!(
                            "library",
                            "Could not persist retired depot keys for {}: {}",
                            crate::core::logger::format_appid(app_id),
                            error
                        ),
                    }
                }
            }

            if let Some(backup) = backup {
                report.manifests_restored =
                    restore_missing_acf_manifests(steam_path, &entry.library_path, app_id, backup);
            }
        }

        fs::remove_file(&lua_path).map_err(|error| {
            format!(
                "Failed to remove Lua file {}: {}",
                lua_path.display(),
                error
            )
        })?;
        report.lua_removed = true;
    }

    // A `.lua.bak` is a stale copy left by older tooling; the scanner ignores
    // it and it would keep advertising the removed game. Best-effort: the Lua
    // is already gone and a locked file must not fail the whole action.
    if backup_path.exists() {
        match fs::remove_file(&backup_path) {
            Ok(()) => report.backup_removed = true,
            Err(error) => crate::desk_log_warn!(
                "library",
                "Could not remove stale backup {}: {}",
                backup_path.display(),
                error
            ),
        }
    }

    crate::desk_log_info!(
        "library",
        "Lua removal for {}: lua_removed={} backup_removed={} archived={} retired_keys_persisted={} manifests_restored={}",
        crate::core::logger::format_appid(app_id),
        report.lua_removed,
        report.backup_removed,
        report.archived,
        report.retired_keys_persisted,
        report.manifests_restored
    );
    Ok(report)
}

/// Restores any `InstalledDepots` manifest missing from Steam's depotcache
/// from the app's local backup directory so Steam can read it during teardown
/// without requesting it from the CDN.
fn restore_missing_acf_manifests(
    steam_path: &str,
    library_path: &str,
    app_id: u32,
    backup: &GameBackup,
) -> usize {
    let acf = SteamAcfEditor::for_app(library_path, app_id);
    let installed = acf.installed_depot_manifests();
    if installed.is_empty() {
        return 0;
    }

    let steam_root = Path::new(steam_path);
    let primary_cache = steam_root.join("depotcache");
    let secondary_cache = steam_root.join("config").join("depotcache");
    let backup_dir = backup.lua_dir();

    let mut restored = 0usize;
    for (depot_id, gid) in installed {
        let file_name = format!("{depot_id}_{gid}.manifest");
        let primary = primary_cache.join(&file_name);
        let secondary = secondary_cache.join(&file_name);
        if primary.exists() || secondary.exists() {
            continue;
        }
        let source = backup_dir.join(&file_name);
        if !source.exists() {
            continue;
        }
        match state_io::copy_atomic(&source, &primary) {
            Ok(()) => {
                restored += 1;
                crate::desk_log_info!(
                    "library",
                    "Restored missing manifest {} from local backup for {} teardown",
                    file_name,
                    crate::core::logger::format_appid(app_id)
                );
            }
            Err(error) => crate::desk_log_warn!(
                "library",
                "Could not restore missing manifest {} for {}: {}",
                file_name,
                crate::core::logger::format_appid(app_id),
                error
            ),
        }
    }
    restored
}
