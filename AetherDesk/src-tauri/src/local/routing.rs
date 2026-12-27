//! File classification, Lua validation, Steam target resolution, and staging router.

use super::single::{LocalInstallReport, MAX_REPORT_FILES};
use crate::core::backup::GameBackup;
use crate::core::paths::LocalAppPaths;
use crate::manifest::pins::LuaManifestPins;
use crate::steam::library::SteamLibraryScanner;
use std::fs;
use std::path::{Path, PathBuf};

/// Validates Steam depot manifest naming: `<depot_id>_<manifest_id>.manifest`.
/// Both depot_id and manifest_id must be non-empty numeric digits.
pub(super) fn is_valid_manifest_filename(file_name: &str) -> bool {
    crate::manifest::resolver::parse_manifest_filename(file_name).is_some()
}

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
pub(super) fn validate_staged_lua_files(current: &Path, app_id: u32) -> Result<(), String> {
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
pub(super) fn install_staged_tree(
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

// Recursive phase walker threads explicit destination paths and transaction state.
#[allow(clippy::too_many_arguments)]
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
pub(super) fn resolve_target_dir(app_id: u32, game_name: &str, steam_path: &Path) -> PathBuf {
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
pub(super) fn create_local_staging(app_id: u32) -> Result<PathBuf, String> {
    crate::core::state_io::create_staging(&LocalAppPaths::temp_dir(), &format!("local_{app_id}"))
}

/// Recursively copy the contents of `src` into `dest`, overwriting existing
/// files.
pub(super) fn copy_dir_contents(src: &Path, dest: &Path) -> Result<(), String> {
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
    use super::super::single::LocalInstallReport;
    use super::{install_staged_tree, resolve_target_dir};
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
}
