// Apply Crack commands (thin Tauri wrapper).
//
// All heavy lifting (archive extraction, locating the real crack files, backup,
// inventory, applying) lives in the Tauri-agnostic engine `crate::crack`.
// This file only resolves the installed game, builds the per-game backup, and
// calls the engine.
use crate::application::store::installation;
use crate::core::backup::GameBackup;
use crate::crack;
use crate::manifest::package::ManifestPackageExtractor;
use crate::providers::luatools::{LuaToolsClient, LuaToolsFixesResponse};
use crate::util::dialog::file_path_to_string;
use crate::util::game_resolver::resolve_installed_game;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri_plugin_dialog::DialogExt;

/// Open the native file picker and return the chosen paths (possibly empty if
/// the user cancelled). Multiple files can be selected at once. The dialog
/// opens in the OS Downloads folder (where crack archives are usually saved).
#[tauri::command]
pub async fn pick_crack_files(app: tauri::AppHandle, _app_id: u32) -> Result<Vec<String>, String> {
    let start_dir = dirs::download_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let picker = app
        .dialog()
        .file()
        .set_title("Select crack file(s)")
        .set_directory(&start_dir);

    let selected = picker.blocking_pick_files();
    // `blocking_pick_files()` returns `Option<Vec<FilePath>>`. `.into_iter()`
    // over the Option yields the inner `Vec<FilePath>` (0 or 1 items), so we
    // must `.flatten()` it before mapping each `FilePath` to a string.
    let mut paths = Vec::new();
    for file_path in selected.into_iter().flatten() {
        if let Some(path) = file_path_to_string(file_path)? {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Apply the selected crack sources to the installed game.
///
/// Each source may be a `.zip`, `.rar`, `.7z` or a loose crack file. The engine
/// extracts (trying the built-in password candidates for protected archives),
/// resolves each file to its real destination in the game, backs up
/// originals & crack files, writes an inventory and applies the crack.
#[tauri::command]
pub async fn apply_crack(
    app: tauri::AppHandle,
    app_id: u32,
    crack_files: Vec<String>,
    vn_patch_mode: Option<bool>,
) -> Result<String, String> {
    let steam_root = crate::commands::command_steam_path(&app)?;
    let _mutation = crate::core::game_mutations::acquire(
        std::path::Path::new(&steam_root),
        app_id,
        "apply_crack",
    )
    .await?;
    crate::core::game_mutations::ensure_current_root(&app, std::path::Path::new(&steam_root))?;
    let game = resolve_installed_game(&app, app_id)?;
    let game_root = PathBuf::from(&game.game_path);
    if crack::has_active_uco2(&game_root) {
        return Err(crack::UCO2_ACTIVE_ERROR.to_string());
    }
    let backup = GameBackup::for_app(app_id)?;

    let vn_patch_mode = vn_patch_mode.unwrap_or(false);
    crate::desk_log_info!(
        "crack",
        "Applying crack for AppID {} with {} source file(s) (vn_patch_mode: {})",
        app_id,
        crack_files.len(),
        vn_patch_mode
    );

    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::core::steam_process::ensure_game_not_running(
            std::path::Path::new(&steam_root),
            app_id,
            Some(&game.name),
        )?;
        crack::apply_crack_pipeline(app_id, &game_root, &backup, &crack_files, vn_patch_mode)
    })
    .await
    .map_err(|e| {
        crate::desk_log_error!("crack", "apply_crack task failed: {e}");
        "Could not apply the crack.".to_string()
    })??;

    crate::desk_log_info!(
        "crack",
        "Successfully applied crack for AppID {}: {} files applied, {} replaced",
        app_id,
        report.applied,
        report.replaced
    );

    apply_outcome(
        "Crack applied",
        report.applied,
        report.replaced,
        &report.files,
        &report.failures,
    )
}

/// Probe crack state from existing backup and recovery journal without
/// creating folders.
#[tauri::command]
pub fn get_crack_status(app_id: u32) -> crack::CrackStatus {
    let status = crack::crack_status(app_id);
    crate::desk_log_debug!(
        "crack",
        "AppID {}: crack status probe -> applied={}",
        app_id,
        status.has_applied_crack
    );
    status
}

const VERIFY_INTEGRITY_STEPS: &str =
    "Steam > Library > right-click the game > Properties > Installed Files > Verify integrity of \
     game files";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveCrackResult {
    pub message: String,
    pub warning: Option<String>,
}

/// Remove the crack currently present in the game install (inventory / saved
/// crack paths). Used when the user declines reusing the saved crack and wants
/// a fresh drop/apply flow instead.
#[tauri::command]
pub async fn remove_applied_crack(
    app: tauri::AppHandle,
    app_id: u32,
) -> Result<RemoveCrackResult, String> {
    let steam_root = crate::commands::command_steam_path(&app)?;
    let _mutation = crate::core::game_mutations::acquire(
        std::path::Path::new(&steam_root),
        app_id,
        "remove_applied_crack",
    )
    .await?;
    crate::core::game_mutations::ensure_current_root(&app, std::path::Path::new(&steam_root))?;
    let game = resolve_installed_game(&app, app_id)?;
    let game_root = PathBuf::from(&game.game_path);
    let backup = GameBackup::for_app(app_id)?;

    crate::desk_log_info!(
        "crack",
        "Removing applied crack from game for AppID {}",
        app_id
    );

    let summary = tauri::async_runtime::spawn_blocking(move || {
        crate::core::steam_process::ensure_game_not_running(
            std::path::Path::new(&steam_root),
            app_id,
            Some(&game.name),
        )?;
        crack::remove_applied_crack_from_game(app_id, &game_root, &backup)
    })
    .await
    .map_err(|e| {
        crate::desk_log_error!("crack", "remove_applied_crack task failed: {e}");
        "Could not remove the applied crack.".to_string()
    })??;

    crate::desk_log_info!(
        "crack",
        "Removed crack for AppID {}: {} game file(s), {} backup file(s), {} missing original(s)",
        app_id,
        summary.removed_from_game,
        summary.removed_from_backup,
        summary.missing_original_backups.len()
    );

    Ok(removal_outcome(summary))
}

/// Fetch the public LuaTools Fixes list for a Steam AppID (`None` on 404).
#[tauri::command]
pub async fn fetch_luatools_fixes(app_id: u32) -> Result<Option<LuaToolsFixesResponse>, String> {
    LuaToolsClient::new().fetch_denuvo_fixes(app_id).await
}

/// Download a LuaTools fix archive (`slot = "fix"`) and apply it through
/// AetherDesk's crack pipeline so backups, recovery, and Manage Crack stay in
/// sync.
///
/// Pre-flight checks run BEFORE hitting `/api/denuvo/download` so an
/// uninstalled, running, UCO2-active, or already-cracked game never spends a
/// daily LuaTools download slot; the same checks are re-verified under the
/// per-game mutation lock after download to prevent TOCTOU races.
#[tauri::command]
pub async fn apply_luatools_fix(
    app: tauri::AppHandle,
    app_id: u32,
    fix_id: String,
    fix_filename: Option<String>,
) -> Result<String, String> {
    let steam_root = crate::commands::command_steam_path(&app)?;
    let preflight_game = resolve_installed_game(&app, app_id)?;
    let preflight_root = PathBuf::from(&preflight_game.game_path);
    if crack::has_active_uco2(&preflight_root) {
        return Err(crack::UCO2_ACTIVE_ERROR.to_string());
    }
    if crack::crack_status(app_id).has_applied_crack {
        return Err(
            "A crack is already applied to this game. Remove it via Manage Crack before applying \
             a LuaTools fix."
                .to_string(),
        );
    }
    {
        let steam_root_check = steam_root.clone();
        let game_name_check = preflight_game.name.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(
                Path::new(&steam_root_check),
                app_id,
                Some(&game_name_check),
            )
        })
        .await
        .map_err(|e| format!("Failed to check running game state: {e}"))??;
    }

    crate::desk_log_info!(
        "luatools_fixes",
        "Pre-flight passed for {} (fix_id='{}'); downloading fix archive",
        crate::core::logger::format_appid(app_id),
        fix_id
    );
    let bytes = LuaToolsClient::new()
        .download_denuvo_slot(&fix_id, "fix")
        .await?;
    let staged = StagedFixTempFile::write(app_id, fix_filename.as_deref(), &bytes)?;

    let _mutation =
        crate::core::game_mutations::acquire(Path::new(&steam_root), app_id, "apply_luatools_fix")
            .await?;
    crate::core::game_mutations::ensure_current_root(&app, Path::new(&steam_root))?;
    let game = resolve_installed_game(&app, app_id)?;
    let game_root = PathBuf::from(&game.game_path);
    if crack::has_active_uco2(&game_root) {
        return Err(crack::UCO2_ACTIVE_ERROR.to_string());
    }
    if crack::crack_status(app_id).has_applied_crack {
        return Err(
            "A crack is already applied to this game. Remove it via Manage Crack before applying \
             a LuaTools fix."
                .to_string(),
        );
    }
    let backup = GameBackup::for_app(app_id)?;
    let staged_source = staged.path().to_string_lossy().to_string();

    crate::desk_log_info!(
        "luatools_fixes",
        "Applying staged LuaTools fix '{}' for {}",
        staged_source,
        crate::core::logger::format_appid(app_id)
    );
    let report = tauri::async_runtime::spawn_blocking(move || {
        // Move `staged` into the blocking task so RAII cleanup runs only after
        // the crack pipeline finishes reading the archive.
        let _staged_guard = staged;
        crate::core::steam_process::ensure_game_not_running(
            Path::new(&steam_root),
            app_id,
            Some(&game.name),
        )?;
        crack::apply_crack_pipeline(app_id, &game_root, &backup, &[staged_source], false)
    })
    .await
    .map_err(|e| {
        crate::desk_log_error!("luatools_fixes", "apply_luatools_fix task failed: {e}");
        "Could not apply the LuaTools fix.".to_string()
    })??;

    crate::desk_log_info!(
        "luatools_fixes",
        "Applied LuaTools fix for {}: {} files applied, {} replaced",
        crate::core::logger::format_appid(app_id),
        report.applied,
        report.replaced
    );
    apply_outcome(
        "LuaTools fix applied",
        report.applied,
        report.replaced,
        &report.files,
        &report.failures,
    )
}

/// Download a LuaTools fix's paired manifest (`slot = "manifest"`), complete
/// any missing pinned manifests, and publish it with updates force-locked.
#[tauri::command]
pub async fn install_luatools_fix_manifest(
    app: tauri::AppHandle,
    app_id: u32,
    fix_id: String,
) -> Result<String, String> {
    let steam_root = crate::commands::command_steam_path(&app)?;
    crate::desk_log_info!(
        "luatools_fixes",
        "Downloading LuaTools fix manifest for {} (fix_id='{}')",
        crate::core::logger::format_appid(app_id),
        fix_id
    );
    let client = LuaToolsClient::new();
    let bytes = client.download_denuvo_slot(&fix_id, "manifest").await?;
    let mut package = ManifestPackageExtractor::from_provider_bytes(app_id, &bytes)?;

    let missing = installation::missing_pins_for_package(
        &steam_root,
        app_id,
        &package.lua_content,
        &package.manifest_files,
    );
    if !missing.is_empty() {
        crate::desk_log_info!(
            "luatools_fixes",
            "Completing {} missing pinned manifest(s) for {} before locked fix commit",
            missing.len(),
            crate::core::logger::format_appid(app_id)
        );
        let completion = client.complete_manifests(app_id, &missing).await;
        if !completion.failed.is_empty() {
            crate::desk_log_warn!(
                "luatools_fixes",
                "Failed to fetch {} manifest(s) while completing fix manifest for {}",
                completion.failed.len(),
                crate::core::logger::format_appid(app_id)
            );
        }
        package.manifest_files.extend(completion.fetched);
    }

    installation::install_locked_fix_manifest(&app, app_id, &steam_root, package, "LuaTools fix")
        .await
}

fn missing_originals_warning(paths: &[PathBuf]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let names = paths
        .iter()
        .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let mut message = format!(
        "The crack was removed, but original backup files could not be found so they were not \
         restored. Verify the game file integrity to restore them: {VERIFY_INTEGRITY_STEPS}."
    );
    if !names.is_empty() {
        message.push_str(&format!(" Missing originals: {names}."));
    }
    Some(message)
}

fn removal_outcome(summary: crack::CrackRemovalSummary) -> RemoveCrackResult {
    let message = match (summary.removed_from_game, summary.removed_from_backup) {
        (game, backup) if game > 0 && backup > 0 => format!(
            "Removed {game} crack file(s) from the game and deleted the saved crack backup."
        ),
        (game, _) if game > 0 => format!("Removed {game} crack file(s) from the game."),
        (_, backup) if backup > 0 => {
            format!("Deleted the saved crack backup ({backup} file(s)).")
        }
        _ => "No applied crack files or saved crack backup were found.".to_string(),
    };
    let warning = missing_originals_warning(&summary.missing_original_backups);
    RemoveCrackResult { message, warning }
}

/// Turn one crack run into the value the UI shows, or into an error.
///
/// A run that applied nothing is an error even when the engine itself
/// returned `Ok`: the VN patch installer reports its launch failure through
/// the report instead of aborting the pipeline, and presenting that as a
/// success would paint a failed crack green. A run that applied some files
/// keeps the success message and appends the failures so nothing is lost.
fn apply_outcome(
    prefix: &str,
    applied: usize,
    replaced: usize,
    files: &[String],
    failures: &[String],
) -> Result<String, String> {
    if applied == 0 {
        if !failures.is_empty() {
            return Err(cap_message(failures.join("; ")));
        }
        if files.is_empty() {
            return Err("No files were applied.".to_string());
        }
    }

    let file_word = if applied == 1 { "file" } else { "files" };
    let mut msg = format!("{prefix} ({applied} {file_word}, {replaced} replaced).");
    if !failures.is_empty() {
        msg.push_str(" Failed: ");
        msg.push_str(&failures.join("; "));
    }
    Ok(cap_message(msg))
}

/// Bound the message length: a crack with many failures must not produce a
/// payload the UI has to render in full.
fn cap_message(mut msg: String) -> String {
    const MAX: usize = 500;
    if msg.len() > MAX {
        let mut cutoff = MAX - 3;
        while !msg.is_char_boundary(cutoff) && cutoff > 0 {
            cutoff -= 1;
        }
        msg.truncate(cutoff);
        msg.push_str("...");
    }
    msg
}

static STAGED_FIX_SEQ: AtomicU64 = AtomicU64::new(1);

/// Sanitizes a remote fix filename to a safe single-segment Windows filename,
/// preserving its extension when present or falling back to `.zip`.
pub(crate) fn sanitize_fix_filename(app_id: u32, fix_filename: Option<&str>) -> String {
    let fallback = format!("{app_id}_fix.zip");
    let Some(raw) = fix_filename.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    let basename = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if basename.is_empty() || basename == "." || basename == ".." {
        return fallback;
    }
    let cleaned: String = basename
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.');
    if cleaned.is_empty() {
        return fallback;
    }
    if Path::new(cleaned).extension().is_none() {
        format!("{cleaned}.zip")
    } else {
        cleaned.to_string()
    }
}

/// RAII staging file for a downloaded LuaTools fix archive. Automatically
/// removes its unique temp directory on drop (success, error, or panic).
pub(crate) struct StagedFixTempFile {
    dir: PathBuf,
    file_path: PathBuf,
}

impl StagedFixTempFile {
    pub(crate) fn write(
        app_id: u32,
        fix_filename: Option<&str>,
        bytes: &[u8],
    ) -> Result<Self, String> {
        let seq = STAGED_FIX_SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "aether_ltfix_{}_{}_{}_{}",
            app_id,
            std::process::id(),
            stamp,
            seq
        ));
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create temporary fix staging folder: {e}"))?;
        let file_name = sanitize_fix_filename(app_id, fix_filename);
        let file_path = dir.join(&file_name);
        if let Err(e) = std::fs::write(&file_path, bytes) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!("Failed to write staged fix archive: {e}"));
        }
        crate::desk_log_debug!(
            "luatools_fixes",
            "Staged LuaTools fix payload ({} bytes) at {}",
            bytes.len(),
            file_path.display()
        );
        Ok(Self { dir, file_path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.file_path
    }
}

impl Drop for StagedFixTempFile {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            crate::desk_log_warn!(
                "luatools_fixes",
                "Failed to clean up staged fix dir {}: {}",
                self.dir.display(),
                e
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_failures_is_an_error_with_just_the_failure_text() {
        let files: Vec<String> = Vec::new();
        let failures =
            vec!["Patch installer failed: ciao.exe: failed to launch ciao.exe".to_string()];

        let outcome = apply_outcome("Crack applied", 0, 0, &files, &failures);

        assert_eq!(
            outcome,
            Err("Patch installer failed: ciao.exe: failed to launch ciao.exe".to_string())
        );
        assert!(!outcome.unwrap_err().contains("Crack applied"));
    }

    #[test]
    fn success_reports_counts_without_listing_filenames() {
        let single = vec!["steam_api64.dll".to_string()];
        assert_eq!(
            apply_outcome("Crack applied", 1, 1, &single, &[]),
            Ok("Crack applied (1 file, 1 replaced).".to_string())
        );

        let multiple = vec![
            "a.dll".to_string(),
            "b.dll".to_string(),
            "c.exe".to_string(),
        ];
        assert_eq!(
            apply_outcome("Saved crack re-applied", 3, 2, &multiple, &[]),
            Ok("Saved crack re-applied (3 files, 2 replaced).".to_string())
        );
    }

    #[test]
    fn partial_success_keeps_the_message_and_appends_the_failure() {
        let files = vec!["a.dll".to_string(), "b.dll".to_string()];
        let failures = vec!["Patch installer failed: ciao.exe: boom".to_string()];

        let outcome = apply_outcome("Crack applied", 2, 1, &files, &failures).unwrap();

        assert!(outcome.starts_with("Crack applied (2 files, 1 replaced)."));
        assert!(!outcome.contains("a.dll"));
        assert!(outcome.contains("Failed: Patch installer failed: ciao.exe: boom"));
    }

    #[test]
    fn nothing_applied_at_all_is_an_error() {
        let outcome = apply_outcome("Crack applied", 0, 0, &[], &[]);

        assert_eq!(outcome, Err("No files were applied.".to_string()));
    }

    #[test]
    fn removal_outcome_formats_game_and_backup_counts() {
        assert_eq!(
            removal_outcome(crack::CrackRemovalSummary {
                removed_from_game: 2,
                removed_from_backup: 2,
                missing_original_backups: Vec::new(),
            }),
            RemoveCrackResult {
                message:
                    "Removed 2 crack file(s) from the game and deleted the saved crack backup."
                        .to_string(),
                warning: None,
            }
        );
        assert_eq!(
            removal_outcome(crack::CrackRemovalSummary {
                removed_from_game: 3,
                removed_from_backup: 0,
                missing_original_backups: Vec::new(),
            }),
            RemoveCrackResult {
                message: "Removed 3 crack file(s) from the game.".to_string(),
                warning: None,
            }
        );
        assert_eq!(
            removal_outcome(crack::CrackRemovalSummary {
                removed_from_game: 0,
                removed_from_backup: 4,
                missing_original_backups: Vec::new(),
            }),
            RemoveCrackResult {
                message: "Deleted the saved crack backup (4 file(s)).".to_string(),
                warning: None,
            }
        );
        assert_eq!(
            removal_outcome(crack::CrackRemovalSummary {
                removed_from_game: 0,
                removed_from_backup: 0,
                missing_original_backups: Vec::new(),
            }),
            RemoveCrackResult {
                message: "No applied crack files or saved crack backup were found.".to_string(),
                warning: None,
            }
        );
    }

    #[test]
    fn removal_outcome_includes_verify_integrity_warning_when_originals_missing() {
        let outcome = removal_outcome(crack::CrackRemovalSummary {
            removed_from_game: 1,
            removed_from_backup: 1,
            missing_original_backups: vec![PathBuf::from("C:/Game/steam_api64.dll")],
        });
        assert_eq!(
            outcome.message,
            "Removed 1 crack file(s) from the game and deleted the saved crack backup."
        );
        let warning = outcome.warning.expect("expected warning");
        assert!(warning.contains("Verify integrity of game files"));
        assert!(warning.contains("steam_api64.dll"));
    }

    #[test]
    fn sanitize_fix_filename_strips_paths_and_invalid_chars_with_zip_fallback() {
        assert_eq!(sanitize_fix_filename(1234, None), "1234_fix.zip");
        assert_eq!(sanitize_fix_filename(1234, Some("   ")), "1234_fix.zip");
        assert_eq!(
            sanitize_fix_filename(1234, Some("../../evil/path/fix.7z")),
            "fix.7z"
        );
        assert_eq!(
            sanitize_fix_filename(1234, Some(r"C:\Temp\my:bad*fix?.rar")),
            "my_bad_fix_.rar"
        );
        assert_eq!(
            sanitize_fix_filename(1234, Some("archive_without_ext")),
            "archive_without_ext.zip"
        );
    }

    #[test]
    fn staged_fix_temp_file_writes_payload_and_cleans_up_on_drop() {
        let dir_path;
        let file_path;
        {
            let staged = StagedFixTempFile::write(4242, Some("custom_fix.zip"), b"PK\x03\x04hello")
                .expect("stage fix");
            file_path = staged.path().to_path_buf();
            dir_path = file_path.parent().expect("parent").to_path_buf();
            assert!(file_path.is_file());
            assert_eq!(
                file_path.file_name().and_then(|n| n.to_str()),
                Some("custom_fix.zip")
            );
            assert_eq!(std::fs::read(&file_path).expect("read"), b"PK\x03\x04hello");
        }
        assert!(
            !file_path.exists() && !dir_path.exists(),
            "temp dir and staged file must be deleted on drop"
        );
    }
}
