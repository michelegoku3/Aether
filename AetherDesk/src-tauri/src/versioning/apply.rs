use std::path::PathBuf;

use crate::manifest::package::ManifestPackageFile;
use crate::manifest::pins::{DepotManifestPin, LuaManifestPins};
use crate::steam::compat::SteamCompat;
use crate::versioning::error::VersionError;
use crate::versioning::model::ApplyVersionReport;

/// Progress callback used by the pipeline: `(percent, human message)`.
pub type ProgressFn<'a> = dyn Fn(u8, &str) + Send + Sync + 'a;

/// Applies the safely resolved portion of a build snapshot. Every step is
/// idempotent and the report always describes the real state that was reached:
///
///  1. validate the game has a stplug-in Lua
///  2. preserve the pre-change Lua into the AetherData backup tree
///     (`backup/<appid>/lua/history/`, deduplicated by content; no `.lua.bak`
///     files are written to stplug-in)
///  3. pin every manifest resolved at or before the target into the Lua;
///     depots outside the available history remain byte-for-byte unchanged —
///     the DLL sees the Lua change through its watcher and asks the client to
///     recheck the affected apps
///  4. count which pinned `.manifest` files already exist locally
///  5. verify the Lua pin count did not change and report
pub fn apply_build_version(
    app_id: u32,
    build_id: u64,
    steam_path: &str,
    pins: &[DepotManifestPin],
    generated_manifests: &[ManifestPackageFile],
    progress: &ProgressFn<'_>,
) -> Result<ApplyVersionReport, VersionError> {
    let lua = LuaManifestPins::new(steam_path.to_string(), app_id);
    if !lua.path_exists() {
        return Err(VersionError::LuaMissing(
            lua.lua_path().display().to_string(),
        ));
    }
    let before_rows = lua.rows_from_file().map_err(VersionError::Lua)?;
    let before_count = before_rows.len();
    crate::desk_log_info!(
        "versioning",
        "Apply pipeline for app {} (build {}): {} Lua depot row(s), {} pin(s) to write",
        app_id,
        build_id,
        before_count,
        pins.len()
    );

    progress(10, "Backing up the game Lua");
    // The pre-change Lua is preserved in the AetherData backup tree
    // (history/ unless already known); no .lua.bak is written to stplug-in.
    let history_dir = crate::core::backup::GameBackup::for_app(app_id)
        .map(|backup| {
            let dir = backup
                .lua_dir()
                .join(crate::core::backup::LUA_HISTORY_SUBDIR);
            if let Ok(pre_lua) = std::fs::read(lua.lua_path()) {
                if let Err(e) = backup.store_history_version(app_id, &pre_lua) {
                    crate::desk_log_warn!(
                        "versioning",
                        "Could not archive pre-change Lua for app {}: {}",
                        app_id,
                        e
                    );
                }
            }
            dir
        })
        .unwrap_or_else(|e| {
            crate::desk_log_warn!(
                "versioning",
                "Backup tree unavailable for app {}: {}",
                app_id,
                e
            );
            std::path::PathBuf::from("unavailable")
        });

    let current_lua = lua.read_lua().map_err(VersionError::Lua)?;
    let (next_lua, apply_result) =
        LuaManifestPins::preview_build_pins(&current_lua, pins).map_err(VersionError::Lua)?;
    let after_preview_count = LuaManifestPins::rows_from_content(&next_lua).len();
    if after_preview_count != before_count {
        return Err(VersionError::Lua(format!(
            "Refusing to apply build {build_id}: setManifestid count would change from {before_count} to {after_preview_count}."
        )));
    }

    // Verify every required pin is either supplied in `generated_manifests` or
    // already present on disk BEFORE touching Steam's files.
    let bundled: std::collections::HashSet<String> = generated_manifests
        .iter()
        .filter(|file| !file.bytes.is_empty())
        .filter_map(|file| {
            std::path::Path::new(&file.file_name)
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_ascii_lowercase)
        })
        .collect();
    let not_bundled: Vec<DepotManifestPin> = pins
        .iter()
        .filter(|pin| {
            !bundled
                .contains(&crate::manifest::resolver::manifest_file_name(pin).to_ascii_lowercase())
        })
        .cloned()
        .collect();
    if !not_bundled.is_empty() {
        let staged = crate::manifest::resolver::verify_available(steam_path, app_id, &not_bundled);
        if !staged.missing.is_empty() {
            return Err(VersionError::Lua(format!(
                "Cannot apply build {build_id}: {} manifest(s) are missing or empty before commit: {}",
                staged.missing.len(),
                crate::manifest::resolver::missing_labels(&staged.missing).join(", ")
            )));
        }
    }

    progress(30, "Installing manifests and pinning build in the Lua");
    // Single atomic transaction: manifests first, Lua last, with automatic
    // rollback of both on any staging/rename failure.
    SteamCompat::new(steam_path)
        .install_lua_and_manifest_files(app_id, &next_lua, generated_manifests)
        .map_err(VersionError::Lua)?;
    crate::desk_log_info!(
        "versioning",
        "Atomic build apply succeeded for app {}: {} pin(s) applied, {} manifest(s) staged",
        app_id,
        apply_result.applied_pins,
        generated_manifests.len()
    );

    // The pinned Lua is a modified version: archive it to history/ right away
    // (the pristine original in the backup is untouched). Best-effort.
    if let Ok(final_lua) = std::fs::read_to_string(lua.lua_path()) {
        match crate::core::backup::GameBackup::for_app(app_id)
            .and_then(|backup| backup.store_history_version(app_id, final_lua.as_bytes()))
        {
            Ok(true) => crate::desk_log_info!(
                "versioning",
                "Lua version archived to history for app {} right after pin apply",
                app_id
            ),
            Ok(false) => crate::desk_log_info!(
                "versioning",
                "Lua version for app {} already known (history unchanged)",
                app_id
            ),
            Err(e) => crate::desk_log_warn!(
                "versioning",
                "History archive failed for app {} (will retry at next Desk start): {}",
                app_id,
                e
            ),
        }
    }

    // Keep the final Lua and every exact manifest it references in the same
    // backup tree. This also captures generated files, not only provider ZIPs.
    if let Ok(final_lua) = std::fs::read_to_string(lua.lua_path()) {
        if let Ok(backup) = crate::core::backup::GameBackup::for_app(app_id) {
            let depotcache = PathBuf::from(steam_path).join("depotcache");
            let backup_report = backup.backup_referenced_manifests(&final_lua, &depotcache);
            if backup_report.errors > 0 || backup_report.missing > 0 {
                crate::desk_log_debug!(
                    "versioning",
                    "Final manifest backup for app {}: {} copied, {} unchanged, {} missing, {} errors",
                    app_id,
                    backup_report.copied,
                    backup_report.unchanged,
                    backup_report.missing,
                    backup_report.errors
                );
            }
        }
    }

    progress(55, "Checking local manifest files");
    let completeness = crate::manifest::resolver::verify_available(steam_path, app_id, pins);
    let manifests_found = completeness.verified;
    let manifests_missing = crate::manifest::resolver::missing_labels(&completeness.missing);
    crate::desk_log_info!(
        "versioning",
        "Local manifests for app {}: {} of {} already in depotcache",
        app_id,
        manifests_found,
        pins.len()
    );
    if !manifests_missing.is_empty() {
        crate::desk_log_error!(
            "versioning",
            "Manifest completion gate failed app_id={} missing={}",
            app_id,
            manifests_missing.len()
        );
        return Err(VersionError::Lua(format!(
            "Build {build_id} was not completed: {} referenced manifest(s) are missing or empty after install",
            manifests_missing.len()
        )));
    }

    progress(95, "Verifying");
    let after_count = lua.rows_from_file().map_err(VersionError::Lua)?.len();
    if after_count != before_count {
        crate::desk_log_error!(
            "versioning",
            "Verification failed for app {}: pin count {} -> {}",
            app_id,
            before_count,
            after_count
        );
        return Err(VersionError::Lua(format!(
            "Verification failed: setManifestid count changed from {} to {} after applying the build. Restore from {} to undo.",
            before_count,
            after_count,
            history_dir.display()
        )));
    }

    // The bar is the only progress the modal shows, so it must reach its end
    // before the report closes the dialog.
    progress(100, "Done");
    Ok(ApplyVersionReport {
        applied_pins: apply_result.applied_pins,
        manifests_found,
        manifests_missing,
        lua_backup_path: Some(history_dir.display().to_string()),
    })
}

#[cfg(test)]
mod atomic_apply_tests {
    use super::*;

    #[test]
    fn apply_build_version_installs_manifests_and_lua_atomically_or_leaves_lua_untouched() {
        let app_id = 987_654_322u32;
        if let Ok(backup) = crate::core::backup::GameBackup::for_app(app_id) {
            let _ = std::fs::remove_dir_all(backup.lua_dir());
        }
        let steam = tempfile::tempdir().expect("temp steam");
        std::fs::write(steam.path().join("steam.exe"), b"fake").unwrap();
        let plugin_dir = steam.path().join("config").join("stplug-in");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::create_dir_all(steam.path().join("depotcache")).unwrap();

        let original_lua = format!("addappid({app_id})\nsetManifestid(101, \"1001\")\n");
        let lua_path = plugin_dir.join(format!("{app_id}.lua"));
        std::fs::write(&lua_path, &original_lua).unwrap();

        let steam_path = steam.path().display().to_string();
        let pins = vec![DepotManifestPin {
            depot_id: 101,
            manifest_id: "2002".to_string(),
        }];
        let noop_progress = |_: u8, _: &str| {};

        // Missing manifest must fail BEFORE modifying Lua.
        let err = apply_build_version(app_id, 12_345_678, &steam_path, &pins, &[], &noop_progress)
            .expect_err("missing manifest must fail pre-commit");
        assert!(err.to_string().contains("101:2002"));
        assert_eq!(std::fs::read_to_string(&lua_path).unwrap(), original_lua);

        // Supplying the generated manifest commits both depotcache and Lua atomically.
        let generated = vec![ManifestPackageFile {
            file_name: "101_2002.manifest".to_string(),
            bytes: b"manifest-2002".to_vec(),
        }];
        let report = apply_build_version(
            app_id,
            12_345_678,
            &steam_path,
            &pins,
            &generated,
            &noop_progress,
        )
        .expect("atomic apply succeeds");
        assert_eq!(report.applied_pins, 1);
        assert_eq!(report.manifests_found, 1);
        assert!(steam
            .path()
            .join("depotcache")
            .join("101_2002.manifest")
            .is_file());
        assert!(std::fs::read_to_string(&lua_path)
            .unwrap()
            .contains("setManifestid(101, \"2002\")"));

        if let Ok(backup) = crate::core::backup::GameBackup::for_app(app_id) {
            let _ = std::fs::remove_dir_all(backup.lua_dir());
        }
    }
}
