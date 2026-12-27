//! Bulk recursive local importer for mixed loose files, folders, and archives.

use super::routing::{app_id_from_lua_stem, is_valid_manifest_filename};
use crate::core::backup::GameBackup;
use crate::core::paths::LocalAppPaths;
use crate::crack::archive;
use crate::manifest::pins::LuaManifestPins;
use crate::steam::compat::SteamCompat;
use std::fs;
use std::path::{Path, PathBuf};

/// Human-readable report of a bulk local import run.
#[derive(Debug, Default)]
pub struct BulkInstallReport {
    pub lua_files: usize,
    pub manifest_files: usize,
    pub unique_apps: usize,
    /// Files that could not be published, with the reason. A bulk import keeps
    /// going, but the UI must not present a partial run as a complete one.
    pub failures: Vec<String>,
}

/// Bulk recursive importer for any combination of loose files, folders, and archives (.zip/.rar/.7z).
/// Searches recursively everywhere, identifies every .lua and .manifest file, and routes them to Steam.
pub fn install_bulk_local_pipeline(
    steam_path: &Path,
    sources: &[String],
    download_games_with_updates_on: bool,
) -> Result<BulkInstallReport, String> {
    if sources.is_empty() {
        return Err("No local files or folders selected.".to_string());
    }

    let steam = SteamCompat::new(&steam_path.display().to_string());
    let plugin_dir = steam.get_plugin_dir();
    let depotcache_dir = steam.get_depotcache_dir();

    fs::create_dir_all(&plugin_dir).map_err(|e| {
        format!(
            "Failed to create plugin dir {}: {}",
            plugin_dir.display(),
            e
        )
    })?;
    fs::create_dir_all(&depotcache_dir).map_err(|e| {
        format!(
            "Failed to create depotcache dir {}: {}",
            depotcache_dir.display(),
            e
        )
    })?;

    let root_staging =
        crate::core::state_io::create_staging(&LocalAppPaths::temp_dir(), "bulk_local")?;

    let mut discovered_lua: Vec<PathBuf> = Vec::new();
    let mut discovered_manifests: Vec<PathBuf> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut counter: usize = 0;

    let result = (|| -> Result<(), String> {
        for source in sources {
            let path = PathBuf::from(source);
            if !path.exists() {
                let reason = format!("{source}: source path does not exist.");
                crate::desk_log_warn!("local", "Bulk import missing source: {}", source);
                failures.push(reason);
                continue;
            }
            explore_and_extract_recursive(
                &path,
                &root_staging,
                &mut discovered_lua,
                &mut discovered_manifests,
                &mut counter,
                0,
            )?;
        }
        Ok(())
    })();

    if let Err(e) = result {
        let _ = fs::remove_dir_all(&root_staging);
        return Err(e);
    }

    if discovered_lua.is_empty() && discovered_manifests.is_empty() {
        let _ = fs::remove_dir_all(&root_staging);
        return Err(if failures.is_empty() {
            "No valid .lua (<appid>.lua) or .manifest (<depotid>_<manifestid>.manifest) files were found in the selected sources.".to_string()
        } else {
            format!(
                "No valid .lua (<appid>.lua) or .manifest (<depotid>_<manifestid>.manifest) files were found in the selected sources: {}",
                failures.join("; ")
            )
        });
    }

    let mut report = BulkInstallReport::default();
    let mut unique_apps = std::collections::HashSet::new();
    let mut valid_lua: Vec<(u32, PathBuf)> = Vec::new();

    // Validate each discovered Lua individually so a single malformed pin or
    // non-numeric filename is isolated in `report.failures` instead of aborting
    // the entire bulk import.
    for lua_path in &discovered_lua {
        let file_label = lua_path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| lua_path.display().to_string());
        let stem = lua_path
            .file_stem()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        let Some(app_id) = app_id_from_lua_stem(&stem) else {
            let reason = format!(
                "{}: filename does not start with a numeric Steam App ID.",
                file_label
            );
            crate::desk_log_warn!("local", "Bulk import skipping Lua: {}", reason);
            failures.push(reason);
            continue;
        };
        let content = match fs::read_to_string(lua_path) {
            Ok(content) => content,
            Err(error) => {
                let reason = format!("{}: failed to read Lua file ({})", file_label, error);
                crate::desk_log_warn!("local", "Bulk import skipping Lua: {}", reason);
                failures.push(reason);
                continue;
            }
        };
        if let Err(error) = LuaManifestPins::validate_content(&content) {
            let reason = format!("{}: malformed pin ({})", file_label, error);
            crate::desk_log_warn!("local", "Bulk import skipping Lua: {}", reason);
            failures.push(reason);
            continue;
        }
        valid_lua.push((app_id, lua_path.clone()));
    }

    if valid_lua.is_empty() && discovered_manifests.is_empty() {
        let _ = fs::remove_dir_all(&root_staging);
        return Err(if failures.is_empty() {
            "No valid .lua (<appid>.lua) or .manifest (<depotid>_<manifestid>.manifest) files were found in the selected sources.".to_string()
        } else {
            format!("Bulk import skipped all files: {}", failures.join("; "))
        });
    }

    let mut app_ids: Vec<u32> = valid_lua.iter().map(|(id, _)| *id).collect();
    app_ids.sort_unstable();
    app_ids.dedup();
    let mut _mutations = Vec::new();
    let mut locked_apps = std::collections::HashSet::new();
    for id in app_ids {
        match crate::core::game_mutations::try_acquire(steam_path, id, "bulk-local") {
            Ok(guard) => _mutations.push(guard),
            Err(e) => {
                crate::desk_log_warn!("local", "Bulk import skipping locked app {}: {}", id, e);
                failures.push(format!("{}.lua: {}", id, e));
                locked_apps.insert(id);
            }
        }
    }

    let mut manifest_copy_failed = false;

    // Route .manifest files first. A Lua whose manifests are missing is a broken
    // entry for Steam, so any manifest failure aborts the Lua phase entirely.
    for manifest_path in &discovered_manifests {
        if let Some(file_name) = manifest_path.file_name() {
            let name_str = file_name.to_string_lossy();
            if is_valid_manifest_filename(&name_str) {
                let dest = depotcache_dir.join(file_name);
                match crate::core::state_io::copy_atomic(manifest_path, &dest) {
                    Ok(()) => report.manifest_files += 1,
                    Err(error) => {
                        crate::desk_log_error!(
                            "local",
                            "Failed to copy manifest {}: {}",
                            manifest_path.display(),
                            error
                        );
                        manifest_copy_failed = true;
                        failures.push(format!("{}: {error}", name_str));
                    }
                }
            }
        }
    }

    if !manifest_copy_failed {
        // Route .lua files last, each one only after its pristine copy is in the
        // per-game backup: restore and uninstall read `lua/<app_id>.lua`.
        for (app_id, lua_path) in &valid_lua {
            let app_id = *app_id;
            if locked_apps.contains(&app_id) {
                continue;
            }
            unique_apps.insert(app_id);
            let bytes = match fs::read(lua_path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    failures.push(format!("{}: {error}", lua_path.display()));
                    continue;
                }
            };
            match GameBackup::for_app(app_id) {
                Ok(backup) => {
                    if let Err(error) = backup.store_original(app_id, &bytes) {
                        failures.push(format!(
                            "{}: pristine backup failed: {error}",
                            lua_path.display()
                        ));
                        continue;
                    }
                }
                Err(error) => {
                    failures.push(format!(
                        "{}: backup unavailable: {error}",
                        lua_path.display()
                    ));
                    continue;
                }
            }
            let live_name = format!("{}.lua", app_id);
            let dest = plugin_dir.join(&live_name);
            match crate::core::state_io::copy_atomic(lua_path, &dest) {
                Ok(()) => {
                    report.lua_files += 1;
                    if download_games_with_updates_on {
                        let lua = LuaManifestPins::new(steam_path.to_path_buf(), app_id);
                        if let Err(error) = lua.set_updates_enabled(true) {
                            failures.push(format!(
                                "{}: update toggle failed: {error}",
                                lua_path.display()
                            ));
                        }
                    }
                }
                Err(error) => {
                    failures.push(format!("{}: {error}", lua_path.display()));
                }
            }
        }
    }

    report.unique_apps = unique_apps.len();
    report.failures = failures;
    let _ = fs::remove_dir_all(&root_staging);

    Ok(report)
}

fn explore_and_extract_recursive(
    current: &Path,
    staging_root: &Path,
    lua_out: &mut Vec<PathBuf>,
    manifest_out: &mut Vec<PathBuf>,
    counter: &mut usize,
    depth: usize,
) -> Result<(), String> {
    if depth > 10 {
        return Ok(());
    }

    let Ok(meta) = fs::symlink_metadata(current) else {
        crate::desk_log_warn!("local", "Skipping unreadable path {}", current.display());
        return Ok(());
    };
    if crate::util::fs::is_symlink_or_reparse_point(&meta) {
        crate::desk_log_warn!(
            "local",
            "Skipping symlink/reparse point {}",
            current.display()
        );
        return Ok(());
    }

    if meta.is_dir() {
        let entries = match fs::read_dir(current) {
            Ok(entries) => entries,
            Err(err) => {
                crate::desk_log_warn!(
                    "local",
                    "Failed to read directory {}: {}",
                    current.display(),
                    err
                );
                return Ok(());
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    crate::desk_log_warn!(
                        "local",
                        "Failed to read entry inside {}: {}",
                        current.display(),
                        err
                    );
                    continue;
                }
            };
            let path = entry.path();
            explore_and_extract_recursive(
                &path,
                staging_root,
                lua_out,
                manifest_out,
                counter,
                depth + 1,
            )?;
        }
    } else if meta.is_file() {
        let ext = current
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let file_name = current
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();

        let stem = current
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();

        if ext == "lua" {
            // Must have a leading numeric App ID extractable from the filename stem
            if app_id_from_lua_stem(&stem).is_some() {
                lua_out.push(current.to_path_buf());
            }
        } else if ext == "manifest" {
            // Must strictly match <depotid>_<manifestid>.manifest
            if is_valid_manifest_filename(&file_name) {
                manifest_out.push(current.to_path_buf());
            }
        } else if matches!(ext.as_str(), "zip" | "rar" | "7z") {
            let sub_staging = staging_root.join(format!("extract_{}", *counter));
            *counter += 1;
            if let Err(err) = fs::create_dir_all(&sub_staging) {
                crate::desk_log_warn!(
                    "local",
                    "Failed to create staging dir {} for {}: {}",
                    sub_staging.display(),
                    current.display(),
                    err
                );
                return Ok(());
            }
            match archive::stage_source(current, &sub_staging, archive::DEFAULT_ARCHIVE_PASSWORDS) {
                Ok(()) => {
                    explore_and_extract_recursive(
                        &sub_staging,
                        staging_root,
                        lua_out,
                        manifest_out,
                        counter,
                        depth + 1,
                    )?;
                }
                Err(err) => {
                    crate::desk_log_warn!(
                        "local",
                        "Failed to stage nested archive {}: {}",
                        current.display(),
                        err
                    );
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::install_bulk_local_pipeline;
    use std::fs;

    /// The bulk importer publishes manifests before Lua and reports a failed
    /// manifest instead of claiming a complete import.
    #[test]
    fn a_failed_manifest_keeps_the_bulk_lua_out_and_is_reported() {
        let temp = tempfile::tempdir().expect("tempdir");
        let steam = temp.path().join("steam");
        let source = temp.path().join("source");
        fs::create_dir_all(&steam).expect("steam");
        fs::create_dir_all(&source).expect("source");
        fs::write(source.join("480.lua"), b"-- lua\n").expect("lua");
        fs::write(source.join("1_2.manifest"), b"manifest").expect("manifest");
        fs::create_dir_all(steam.join("depotcache").join("1_2.manifest")).expect("blocker");

        let report =
            install_bulk_local_pipeline(&steam, &[source.display().to_string()], false).unwrap();

        assert_eq!(report.manifest_files, 0);
        assert_eq!(report.lua_files, 0);
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].contains("1_2.manifest"));
        assert!(!steam.join("config/stplug-in/480.lua").exists());
    }

    #[test]
    fn broken_pin_and_non_numeric_lua_do_not_abort_valid_bulk_imports() {
        let temp = tempfile::tempdir().expect("tempdir");
        let steam = temp.path().join("steam");
        let source = temp.path().join("source");
        fs::create_dir_all(&steam).expect("steam");
        fs::create_dir_all(&source).expect("source");
        fs::write(
            source.join("480.lua"),
            b"addappid(480)\nsetManifestid(481, \"123456789\")\n",
        )
        .expect("valid lua");
        fs::write(
            source.join("730.lua"),
            b"addappid(730)\nsetManifestid(731, \"not-a-gid\")\n",
        )
        .expect("broken pin lua");
        fs::write(source.join("readme.lua"), b"-- not an app id\n").expect("non numeric lua");

        let report =
            install_bulk_local_pipeline(&steam, &[source.display().to_string()], false).unwrap();

        assert_eq!(report.lua_files, 1);
        assert_eq!(report.unique_apps, 1);
        assert_eq!(report.failures.len(), 1);
        assert!(steam.join("config/stplug-in/480.lua").exists());
        assert!(!steam.join("config/stplug-in/730.lua").exists());
        assert!(report.failures.iter().any(|f| f.contains("730.lua")));
    }

    #[test]
    fn bulk_import_returns_err_when_every_lua_is_invalid() {
        let temp = tempfile::tempdir().expect("tempdir");
        let steam = temp.path().join("steam");
        let source = temp.path().join("source");
        fs::create_dir_all(&steam).expect("steam");
        fs::create_dir_all(&source).expect("source");
        fs::write(
            source.join("730.lua"),
            b"addappid(730)\nsetManifestid(731, \"bad-gid\")\n",
        )
        .expect("broken pin lua");

        let err = install_bulk_local_pipeline(&steam, &[source.display().to_string()], false)
            .unwrap_err();
        assert!(err.contains("730.lua"), "{err}");
    }

    #[test]
    fn bulk_import_records_missing_source_while_installing_valid_lua() {
        let temp = tempfile::tempdir().expect("tempdir");
        let steam = temp.path().join("steam");
        let source = temp.path().join("source");
        let missing = temp.path().join("does_not_exist.zip");
        fs::create_dir_all(&steam).expect("steam");
        fs::create_dir_all(&source).expect("source");
        fs::write(source.join("480.lua"), b"addappid(480)\n").expect("valid lua");

        let report = install_bulk_local_pipeline(
            &steam,
            &[source.display().to_string(), missing.display().to_string()],
            false,
        )
        .unwrap();

        assert_eq!(report.lua_files, 1);
        assert!(steam.join("config/stplug-in/480.lua").exists());
        assert_eq!(report.failures.len(), 1);
        assert!(
            report.failures[0].contains("does_not_exist.zip"),
            "unexpected failure: {:?}",
            report.failures
        );
    }

    #[test]
    fn bulk_import_returns_err_naming_missing_source_when_nothing_valid() {
        let temp = tempfile::tempdir().expect("tempdir");
        let steam = temp.path().join("steam");
        let missing = temp.path().join("missing_folder");
        fs::create_dir_all(&steam).expect("steam");

        let err = install_bulk_local_pipeline(&steam, &[missing.display().to_string()], false)
            .unwrap_err();
        assert!(err.contains("missing_folder"), "{err}");
    }
}
