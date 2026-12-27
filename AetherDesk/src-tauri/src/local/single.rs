//! Single-game local install pipeline.

use super::routing::{
    copy_dir_contents, create_local_staging, install_staged_tree, resolve_target_dir,
    validate_staged_lua_files,
};
use crate::core::backup::GameBackup;
use crate::crack::archive;
use crate::manifest::pins::LuaManifestPins;
use crate::steam::compat::SteamCompat;
use std::path::{Path, PathBuf};

/// Human-readable summary of one local install run.
#[derive(Debug, Default)]
pub struct LocalInstallReport {
    /// Number of source files/folders processed.
    pub sources: usize,
    /// Number of files written into Steam (all destinations combined).
    pub applied: usize,
    /// Number of `.lua` files installed into `config/stplug-in`.
    pub lua_files: usize,
    /// Number of `.manifest` files installed into `depotcache`.
    pub manifest_files: usize,
    /// Absolute path of the Steam game folder used for regular game files.
    pub target: String,
    /// Steam-relative paths of the installed files (capped for display).
    pub files: Vec<String>,
}

/// Maximum number of relative paths kept in the report (the UI truncates the
/// message anyway; this avoids unbounded memory use on huge games).
pub(super) const MAX_REPORT_FILES: usize = 500;

/// Run the local install pipeline for the given sources.
///
/// Lua and manifest files found anywhere in the staged content are routed to
/// their Steam system folders (`config/stplug-in` and `depotcache`); every
/// other file goes into the game's Steam install directory: if the game is
/// already installed (appmanifest present) its current folder is reused,
/// otherwise `<steam>/steamapps/common/<game name>` is created in the Steam
/// root library.
pub fn install_local_pipeline(
    app_id: u32,
    game_name: &str,
    steam_path: &Path,
    sources: &[String],
    download_games_with_updates_on: bool,
) -> Result<LocalInstallReport, String> {
    if sources.is_empty() {
        crate::desk_log_info!(
            "local",
            "Local install aborted for AppID {}: no source files selected",
            app_id
        );
        return Err("No local files selected.".to_string());
    }

    crate::desk_log_info!(
        "local",
        "Local install pipeline started for AppID {} ({}): {} source(s), steam root {}",
        app_id,
        game_name,
        sources.len(),
        steam_path.display()
    );

    let _mutation = crate::core::game_mutations::try_acquire(steam_path, app_id, "local-install")?;
    let game_dir = resolve_target_dir(app_id, game_name, steam_path);
    crate::desk_log_info!(
        "local",
        "Resolved game folder for AppID {}: {}",
        app_id,
        game_dir.display()
    );
    // Note: the game folder is created lazily by `install_staged_tree` only
    // when a real game file is written, so a sourceset containing only
    // lua/manifest files does not leave an empty folder behind.

    // Steam system folders for routed files (same locations used by the
    // online download pipeline: Lua configs and depot manifests).
    let steam = SteamCompat::new(&steam_path.display().to_string());
    let plugin_dir = steam.get_plugin_dir();
    let depotcache_dir = steam.get_depotcache_dir();
    crate::desk_log_info!(
        "local",
        "Routing folders: lua → {}, manifest → {}",
        plugin_dir.display(),
        depotcache_dir.display()
    );

    let backup = GameBackup::for_app(app_id)?;
    let lua_backup_dir = backup.lua_dir();
    let staging = create_local_staging(app_id)?;
    crate::desk_log_info!(
        "local",
        "Staging folder created: {} (lua backup: {})",
        staging.display(),
        lua_backup_dir.display()
    );

    let mut report = LocalInstallReport {
        target: game_dir.display().to_string(),
        ..LocalInstallReport::default()
    };

    // Ensure staging is cleaned up even when a source fails mid-way.
    let result = (|| -> Result<(), String> {
        for source in sources {
            report.sources += 1;
            let source_path = PathBuf::from(source.as_str());
            crate::desk_log_info!(
                "local",
                "Processing source {}/{}: {}",
                report.sources,
                sources.len(),
                source_path.display()
            );

            if !source_path.exists() {
                crate::desk_log_error!(
                    "local",
                    "Local source not found: {}",
                    source_path.display()
                );
                return Err(format!("Local file not found: {}", source_path.display()));
            }

            if source_path.is_dir() {
                // A dropped folder is staged as-is, preserving its structure.
                crate::desk_log_info!(
                    "local",
                    "Source is a folder, staging its contents as-is: {}",
                    source_path.display()
                );
                copy_dir_contents(&source_path, &staging)?;
            } else {
                // Archives (.zip/.rar/.7z) are extracted; anything else is
                // staged as a loose file by the shared archive helper.
                let extension = source_path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(extension.as_str(), "zip" | "rar" | "7z") {
                    crate::desk_log_info!(
                        "local",
                        "Source is a .{} archive, extracting into staging",
                        extension
                    );
                } else {
                    crate::desk_log_info!(
                        "local",
                        "Source is a loose file, staging it as-is (extension: {})",
                        if extension.is_empty() {
                            "<none>"
                        } else {
                            extension.as_str()
                        }
                    );
                }
                archive::stage_source(&source_path, &staging, archive::DEFAULT_ARCHIVE_PASSWORDS)?;
            }

            // Validate before touching Steam: every staged .lua must belong to
            // the selected game, otherwise the whole source is rejected and
            // nothing is copied (no partial installs).
            validate_staged_lua_files(&staging, app_id)?;

            // Route the staged tree into the right Steam locations. The helper
            // publishes manifests and game files before any Lua.
            install_staged_tree(
                app_id,
                &staging,
                &staging,
                &game_dir,
                &plugin_dir,
                &depotcache_dir,
                &backup,
                &mut report,
            )?;
            crate::desk_log_info!(
                "local",
                "Source {} routed into Steam (running totals: {} file(s), {} lua, {} manifest)",
                source_path.display(),
                report.applied,
                report.lua_files,
                report.manifest_files
            );

            // Clear staged files before processing the next source.
            archive::clear_staging_contents(&staging)?;
        }
        Ok(())
    })();

    // Best-effort cleanup regardless of success/error.
    let _ = archive::remove_staging(&staging);
    crate::desk_log_info!("local", "Staging folder cleaned up: {}", staging.display());

    if let Err(error) = &result {
        crate::desk_log_error!(
            "local",
            "Local install pipeline failed for AppID {}: {}",
            app_id,
            error
        );
    }

    result?;
    if report.lua_files > 0 && download_games_with_updates_on {
        let lua = LuaManifestPins::new(steam_path.to_path_buf(), app_id);
        lua.set_updates_enabled(true)?;
        let installed = lua.read_lua()?;
        // The toggle rewrote the pins, so this Lua is a variant: it is
        // archived in the history, the original keeps the pristine version.
        GameBackup::for_app(app_id)?.backup_lua_variant(app_id, &installed, &[])?;
    }
    Ok(report)
}
