// Local install engine.
//
// Owns the full "Local download" pipeline for one game:
//   stage each source (zip/rar/7z archive or loose file/folder) → route the
//   staged content into Steam:
//     * `*.lua`      → `<Steam>/config/stplug-in`   (Lua unlock files)
//     * `*.manifest` → `<Steam>/depotcache`         (depot decryption manifests)
//     * anything else → the game's folder in `steamapps/common/<game>`
//
// Lua/manifest files are also mirrored into the per-game
// `AetherData/backup/<app_id>/lua` folder, matching the central Lua-backup
// step of the online download pipeline.
//
// Like the crack engine, this module is deliberately Tauri-agnostic: it only
// needs the App ID, the game name, the Steam root and the list of source
// paths. The thin Tauri command in `commands/local.rs` is just a wrapper
// around it.
use crate::core::backup::GameBackup;
use crate::core::paths::LocalAppPaths;
use crate::crack::archive;
use crate::manifest::pins::LuaManifestPins;
use crate::steam::compat::SteamCompat;
use crate::steam::library::SteamLibraryScanner;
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

/// Validates Steam depot manifest naming: `<depot_id>_<manifest_id>.manifest`.
/// Both depot_id and manifest_id must be non-empty numeric digits.
pub fn is_valid_manifest_filename(file_name: &str) -> bool {
    let Some(stem) = file_name
        .strip_suffix(".manifest")
        .or_else(|| file_name.strip_suffix(".MANIFEST"))
    else {
        return false;
    };
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() != 2 {
        return false;
    }
    !parts[0].is_empty()
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && !parts[1].is_empty()
        && parts[1].chars().all(|c| c.is_ascii_digit())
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
    let mut counter: usize = 0;

    let result = (|| -> Result<(), String> {
        for source in sources {
            let path = PathBuf::from(source);
            if !path.exists() {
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
        return Err("No valid .lua (<appid>.lua) or .manifest (<depotid>_<manifestid>.manifest) files were found in the selected sources.".to_string());
    }

    let mut report = BulkInstallReport::default();
    let mut unique_apps = std::collections::HashSet::new();
    let mut failures: Vec<String> = Vec::new();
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
    #[cfg(windows)]
    let is_reparse = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x0400 != 0
    };
    #[cfg(not(windows))]
    let is_reparse = false;
    if meta.file_type().is_symlink() || is_reparse {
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
const MAX_REPORT_FILES: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalFileKind {
    Lua,
    Manifest,
    GameFile,
}

pub(crate) fn classify_local_file(path: &Path) -> LocalFileKind {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "lua" => LocalFileKind::Lua,
        "manifest" => LocalFileKind::Manifest,
        _ => LocalFileKind::GameFile,
    }
}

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

/// Reads the leading numeric AppID from provider-style Lua names. Supports the
/// canonical `<appid>.lua` and build-labelled `<appid>_<buildid>.lua` forms
/// without accepting an AppID that merely appears later in an unrelated name.
pub(crate) fn app_id_from_lua_stem(stem: &str) -> Option<u32> {
    let digit_count = stem
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .count();
    if digit_count == 0 {
        return None;
    }
    stem[..digit_count].parse().ok()
}

/// Recursively validate every staged `.lua` file: its leading App ID must
/// match the selected game. A Lua for a different App ID means the archive
/// belongs to a different game, so the source is rejected before Steam is
/// touched. Build-labelled names are canonicalized during routing.
fn validate_staged_lua_files(current: &Path, app_id: u32) -> Result<(), String> {
    for entry in fs::read_dir(current)
        .map_err(|error| format!("Failed to read folder {}: {}", current.display(), error))?
    {
        let entry = entry.map_err(|error| format!("Failed to read entry: {}", error))?;
        let path = entry.path();

        if path.is_dir() {
            validate_staged_lua_files(&path, app_id)?;
            continue;
        }

        let is_lua = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("lua"))
            .unwrap_or(false);
        if !is_lua {
            continue;
        }

        let file_name = entry.file_name().to_string_lossy().to_string();
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();

        match app_id_from_lua_stem(&stem) {
            Some(lua_app_id) if lua_app_id == app_id => {
                let content = fs::read_to_string(&path).map_err(|error| {
                    format!(
                        "Failed to read Lua file {} for validation: {}",
                        file_name, error
                    )
                })?;
                LuaManifestPins::validate_content(&content)
                    .map_err(|error| format!("Lua file {} is malformed: {}", file_name, error))?;
                crate::desk_log_info!(
                    "local",
                    "Lua file {} validated: leading App ID and decimal manifest GIDs match the selected game ({})",
                    file_name,
                    app_id
                );
            }
            Some(lua_app_id) => {
                crate::desk_log_error!("local", "Lua file {} belongs to App ID {} but the selected game is App ID {}: refusing to install", file_name, lua_app_id, app_id);
                return Err(format!(
                    "The Lua file {} belongs to App ID {}, but the selected game is App ID {}. They are not the same game: installation aborted.",
                    file_name, lua_app_id, app_id
                ));
            }
            None => {
                crate::desk_log_error!(
                    "local",
                    "Lua file {} has no leading numeric App ID: refusing to install",
                    file_name
                );
                return Err(format!(
                    "The Lua file {} does not start with a Steam App ID, so it cannot be verified against the selected game. Accepted names include <appid>.lua and <appid>_<buildid>.lua.",
                    file_name
                ));
            }
        }
    }

    Ok(())
}

/// Recursively walk the staged tree and copy every file to its destination:
/// `.lua` files into `config/stplug-in`, `.manifest` files into `depotcache`
/// (both flattened by file name, as Steam expects), everything else into the
/// game folder preserving its relative structure. Lua/manifest files are also
/// mirrored into the per-game `lua` backup folder in AetherData, matching the
/// central Lua-backup step of the online download pipeline. Existing files are
/// overwritten.
/// Publish order for a staged tree. Steam reads a Lua as soon as it appears,
/// so every file it references must be in place before the Lua phase runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PublishPhase {
    BeforeLua,
    Lua,
}

/// Routes every staged file, manifests and game files first and Lua last.
fn install_staged_tree(
    app_id: u32,
    root: &Path,
    current: &Path,
    game_dir: &Path,
    plugin_dir: &Path,
    depotcache_dir: &Path,
    backup: &GameBackup,
    report: &mut LocalInstallReport,
) -> Result<(), String> {
    install_staged_tree_phase(
        app_id,
        root,
        current,
        game_dir,
        plugin_dir,
        depotcache_dir,
        backup,
        report,
        PublishPhase::BeforeLua,
    )?;
    install_staged_tree_phase(
        app_id,
        root,
        current,
        game_dir,
        plugin_dir,
        depotcache_dir,
        backup,
        report,
        PublishPhase::Lua,
    )
}

fn install_staged_tree_phase(
    app_id: u32,
    root: &Path,
    current: &Path,
    game_dir: &Path,
    plugin_dir: &Path,
    depotcache_dir: &Path,
    backup: &GameBackup,
    report: &mut LocalInstallReport,
    phase: PublishPhase,
) -> Result<(), String> {
    for entry in fs::read_dir(current)
        .map_err(|error| format!("Failed to read folder {}: {}", current.display(), error))?
    {
        let entry = entry.map_err(|error| format!("Failed to read entry: {}", error))?;
        let path = entry.path();

        if path.is_dir() {
            install_staged_tree_phase(
                app_id,
                root,
                &path,
                game_dir,
                plugin_dir,
                depotcache_dir,
                backup,
                report,
                phase,
            )?;
            continue;
        }

        let file_kind_now = classify_local_file(&path);
        if (phase == PublishPhase::BeforeLua && file_kind_now == LocalFileKind::Lua)
            || (phase == PublishPhase::Lua && file_kind_now != LocalFileKind::Lua)
        {
            continue;
        }

        let file_kind = classify_local_file(&path);
        let file_name = entry.file_name();

        let (dest, display_path, also_backup) = match file_kind {
            LocalFileKind::Lua => {
                report.lua_files += 1;
                // Steam loads only <appid>.lua. Provider files may preserve a
                // build suffix (<appid>_<buildid>.lua); validation above proves
                // the leading AppID belongs to the selected game, then routing
                // canonicalizes the live filename while backup keeps the source.
                let live_name = format!("{}.lua", app_id);
                crate::desk_log_info!(
                    "local",
                    "Routing lua file {} → config/stplug-in/{}",
                    file_name.to_string_lossy(),
                    live_name
                );
                (
                    plugin_dir.join(&live_name),
                    format!("config/stplug-in/{}", live_name),
                    true,
                )
            }
            LocalFileKind::Manifest => {
                report.manifest_files += 1;
                crate::desk_log_info!(
                    "local",
                    "Routing manifest file {} → depotcache",
                    file_name.to_string_lossy()
                );
                (
                    depotcache_dir.join(&file_name),
                    format!("depotcache/{}", file_name.to_string_lossy()),
                    true,
                )
            }
            LocalFileKind::GameFile => {
                let relative = path
                    .strip_prefix(root)
                    .map(|rel| rel.to_path_buf())
                    .unwrap_or_else(|_| PathBuf::from(&file_name));
                crate::desk_log_info!(
                    "local",
                    "Routing game file {} → {}",
                    relative.display(),
                    game_dir.display()
                );
                (
                    game_dir.join(&relative),
                    format!("game/{}", relative.display()),
                    false,
                )
            }
        };

        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!("Failed to create folder {}: {}", parent.display(), error)
            })?;
        }
        crate::core::state_io::copy_atomic(&path, &dest).map_err(|error| {
            format!(
                "Failed to copy file {} to {}: {}",
                path.display(),
                dest.display(),
                error
            )
        })?;

        // Keep the per-game Lua backup in sync (same role as
        // `GameBackup::backup_lua_artifacts` for online downloads).
        if also_backup {
            // The mirror is written atomically: a restore installs this file as
            // the pristine Lua, so an interrupted import must not leave a
            // truncated backup behind.
            let bytes = fs::read(&path).map_err(|error| {
                format!(
                    "Failed to read file {} for the backup: {}",
                    path.display(),
                    error
                )
            })?;
            if file_kind == LocalFileKind::Lua {
                // Canonical name, atomic write, and the replaced pristine is
                // archived in history/: the same contract as a downloaded Lua.
                backup.store_original(app_id, &bytes)?;
            } else {
                crate::core::state_io::write_atomic(&backup.lua_dir().join(&file_name), &bytes)
                    .map_err(|error| {
                        format!(
                            "Failed to back up file {} to {}: {}",
                            path.display(),
                            backup.lua_dir().join(&file_name).display(),
                            error
                        )
                    })?;
            }
            crate::desk_log_info!(
                "local",
                "Mirrored {} into AetherData lua backup",
                file_name.to_string_lossy()
            );
        }

        report.applied += 1;
        if report.files.len() < MAX_REPORT_FILES {
            report.files.push(display_path);
        }
    }

    Ok(())
}

/// Resolve the Steam folder the local game content must be installed into.
fn resolve_target_dir(app_id: u32, game_name: &str, steam_path: &Path) -> PathBuf {
    // If the game already has an appmanifest, install into its current folder
    // (whichever library it lives in, whatever Steam calls it).
    let scanner = SteamLibraryScanner::new(steam_path.to_path_buf());
    if let Some(game) = scanner
        .scan_installed_games()
        .into_iter()
        .find(|game| game.id == app_id)
    {
        // "Steam holds an appmanifest" is the condition, not "content is
        // complete": a game Steam is still writing already has its REAL
        // `installdir`, and falling back to a sanitized display name would
        // create a second folder next to the one Steam is filling.
        if game.has_appmanifest() && !game.game_path.trim().is_empty() {
            let existing = PathBuf::from(&game.game_path);
            if existing.is_dir() {
                crate::desk_log_info!(
                    "local",
                    "AppID {} is already installed, reusing its folder: {}",
                    app_id,
                    existing.display()
                );
                return existing;
            }
            crate::desk_log_info!(
                "local",
                "AppID {} has an appmanifest but its folder is missing: {}",
                app_id,
                existing.display()
            );
        }
    }

    // Otherwise create the folder in the Steam root library under
    // steamapps/common/<game name>.
    let resolved = steam_path
        .join("steamapps")
        .join("common")
        .join(sanitize_folder_name(game_name, app_id));

    crate::desk_log_info!(
        "local",
        "AppID {} is not installed, target folder will be {} (library: {})",
        app_id,
        resolved.display(),
        steam_path.display()
    );

    resolved
}

/// Turn a game name into a valid Windows folder name.
fn sanitize_folder_name(game_name: &str, app_id: u32) -> String {
    let sanitized: String = game_name
        .chars()
        .filter(|ch| !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    let sanitized = sanitized
        .trim()
        .trim_end_matches(['.', ' '])
        .trim()
        .to_string();
    if sanitized.is_empty() {
        crate::desk_log_info!(
            "local",
            "Game name sanitizes to an empty folder name, falling back to app_{}",
            app_id
        );
        format!("app_{}", app_id)
    } else {
        sanitized
    }
}

/// Create a unique staging directory for a local install run.
///
/// Lives under `AetherData/temp` (like the crack staging) so Defender
/// exclusions on AetherData also cover local installs.
fn create_local_staging(app_id: u32) -> Result<PathBuf, String> {
    crate::core::state_io::create_staging(&LocalAppPaths::temp_dir(), &format!("local_{app_id}"))
}

/// Recursively copy the contents of `src` into `dest`, overwriting existing
/// files.
fn copy_dir_contents(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest)
        .map_err(|error| format!("Failed to create folder {}: {}", dest.display(), error))?;

    for entry in fs::read_dir(src)
        .map_err(|error| format!("Failed to read folder {}: {}", src.display(), error))?
    {
        let entry = entry.map_err(|error| format!("Failed to read entry: {}", error))?;
        let path = entry.path();
        let target = dest.join(entry.file_name());

        if path.is_dir() {
            copy_dir_contents(&path, &target)?;
        } else {
            fs::copy(&path, &target).map_err(|error| {
                format!(
                    "Failed to copy file {} to {}: {}",
                    path.display(),
                    target.display(),
                    error
                )
            })?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        install_bulk_local_pipeline, install_staged_tree, resolve_target_dir, LocalInstallReport,
    };
    use crate::core::backup::GameBackup;
    use std::fs;

    /// Steam root with a Lua entry and an appmanifest whose `StateFlags` says
    /// Steam is still writing the content (1026 = Update Required + Started).
    fn steam_root_with_installing_game(app_id: u32) -> tempfile::TempDir {
        steam_root_with_state(app_id, "1026")
    }

    /// Steam root with a Lua entry and an arbitrary ACF `StateFlags`.
    fn steam_root_with_state(app_id: u32, state_flags: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp steam root");
        fs::create_dir_all(dir.path().join("config").join("stplug-in")).expect("stplug-in");
        fs::create_dir_all(dir.path().join("steamapps").join("common")).expect("steamapps");
        fs::write(
            dir.path()
                .join("config")
                .join("stplug-in")
                .join(format!("{app_id}.lua")),
            format!("-- Game {app_id}\naddappid({app_id}, 1, \"key\")\n"),
        )
        .expect("lua");
        fs::write(
            dir.path()
                .join("steamapps")
                .join(format!("appmanifest_{app_id}.acf")),
            format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\t\"{app_id}\"\n\t\"StateFlags\"\t\t\"{state_flags}\"\n\t\"installdir\"\t\t\"Steam Folder Name\"\n}}\n"
            ),
        )
        .expect("acf");
        dir
    }

    #[test]
    fn a_game_steam_is_still_writing_keeps_steams_own_folder() {
        // Steam's `installdir` and the display name differ on purpose: falling
        // back to the sanitized display name would create a second folder next
        // to the one Steam is filling.
        let root = steam_root_with_installing_game(1600);
        let steam_folder = root
            .path()
            .join("steamapps")
            .join("common")
            .join("Steam Folder Name");
        fs::create_dir_all(&steam_folder).expect("steam game folder");

        let target = resolve_target_dir(1600, "Totally Different Display Name", root.path());

        assert_eq!(target, steam_folder);
    }

    #[test]
    fn a_paused_download_also_keeps_steams_own_folder() {
        // Update Paused + Locked + Update Required: the download was cancelled
        // before Steam wrote the content. The ACF still names the real folder,
        // so a local import must not create a second one next to it.
        let root = steam_root_with_state(1601, "530");
        let steam_folder = root
            .path()
            .join("steamapps")
            .join("common")
            .join("Steam Folder Name");
        fs::create_dir_all(&steam_folder).expect("steam game folder");

        let target = resolve_target_dir(1601, "Totally Different Display Name", root.path());

        assert_eq!(target, steam_folder);
    }

    /// A local import mirrors the imported Lua into the per-game backup under
    /// the canonical name, so a restore installs the imported bytes even when
    /// the source kept a build suffix.
    #[test]
    fn an_imported_lua_is_mirrored_into_the_backup_under_the_canonical_name() {
        let temp = tempfile::tempdir().expect("tempdir");
        let staging = temp.path().join("staging");
        let plugin_dir = temp.path().join("stplug-in");
        let depotcache_dir = temp.path().join("depotcache");
        let game_dir = temp.path().join("game");
        let backup = GameBackup::for_tests(temp.path().join("backup"));
        for directory in [&staging, &plugin_dir, &depotcache_dir, &game_dir] {
            fs::create_dir_all(directory).expect("dir");
        }
        let imported = b"-- imported lua\n";
        fs::write(staging.join("1600_123456.lua"), imported).expect("lua");

        let mut report = LocalInstallReport::default();
        install_staged_tree(
            1600,
            &staging,
            &staging,
            &game_dir,
            &plugin_dir,
            &depotcache_dir,
            &backup,
            &mut report,
        )
        .expect("route the staged tree");

        // The live Lua goes to Steam, the mirror to the per-game backup.
        assert_eq!(
            fs::read(plugin_dir.join("1600.lua")).expect("live lua"),
            imported
        );
        assert_eq!(
            fs::read(backup.lua_dir().join("1600.lua")).expect("mirrored backup"),
            imported
        );
        assert!(
            !backup.lua_dir().join("1600_123456.lua").exists(),
            "the backup keeps the canonical name"
        );
    }

    /// A Lua is published only after the files it references: a failed manifest
    /// copy must leave `stplug-in` without the new entry.
    #[test]
    fn a_failed_manifest_copy_keeps_the_lua_unpublished() {
        let temp = tempfile::tempdir().expect("tempdir");
        let staging = temp.path().join("staging");
        let plugin_dir = temp.path().join("stplug-in");
        let depotcache_dir = temp.path().join("depotcache");
        let game_dir = temp.path().join("game");
        let backup = GameBackup::for_tests(temp.path().join("backup"));
        for directory in [&staging, &plugin_dir, &depotcache_dir, &game_dir] {
            fs::create_dir_all(directory).expect("dir");
        }
        fs::write(staging.join("1600.lua"), b"-- imported lua\n").expect("lua");
        fs::write(staging.join("1_2.manifest"), b"manifest").expect("manifest");
        // A directory at the destination makes the atomic rename fail.
        fs::create_dir_all(depotcache_dir.join("1_2.manifest")).expect("blocker");

        let mut report = LocalInstallReport::default();
        let error = install_staged_tree(
            1600,
            &staging,
            &staging,
            &game_dir,
            &plugin_dir,
            &depotcache_dir,
            &backup,
            &mut report,
        )
        .unwrap_err();

        assert!(error.contains("1_2.manifest"), "{error}");
        assert!(
            !plugin_dir.join("1600.lua").exists(),
            "the lua must wait for its manifests"
        );
    }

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
}
