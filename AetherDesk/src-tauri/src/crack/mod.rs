// Crack application engine.
//
// Owns the full "apply crack" pipeline for one game:
//   extract each source (zip/rar/7z/plain) → resolve each file's destination
//   in the game → back up originals & crack files → record the recovery
//   journal → copy into the game.
//
// This module is deliberately Tauri- and Steam-agnostic: it only needs the
// game's install root, the per-game `GameBackup`, and the list of source paths.
// The thin Tauri command in `commands/crack.rs` is just a wrapper around it.
pub mod apply;
pub mod archive;
pub mod hashing;
pub mod io;
pub mod locate;
pub mod paths;
pub mod recovery;

#[cfg(test)]
pub(crate) use apply::{active_tracked_paths, apply_staged_files};

use crate::core::backup::GameBackup;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::{Child, ExitStatus};
#[cfg(target_os = "windows")]
use std::thread;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

/// Human-readable summary of one crack application run.
#[derive(Debug, Default)]
pub struct CrackReport {
    /// Number of source files processed (archives or loose files).
    pub sources: usize,
    /// Number of files applied to the game.
    pub applied: usize,
    /// Number of existing game files that were backed up (replaced).
    pub replaced: usize,
    /// Relative paths of all applied files.
    pub files: Vec<String>,
    /// Sources that produced no applied file, in the order they were tried.
    ///
    /// Kept apart from `files` because a failure is not an applied path: the
    /// command layer turns a run with only failures into an error instead of a
    /// success message listing nothing.
    pub failures: Vec<String>,
}

/// Launch the VN patch installer with `game_root` as its working directory and
/// report how it ended.
///
/// The caller counts the patch as applied only on `Ok(())`, so a failure to
/// start the installer or a non-zero exit code stays an error instead of being
/// swallowed. The wait is bounded: a graphical installer stays alive until the
/// user closes it, and the pipeline holds the per-game mutation lock while it
/// waits.
pub(crate) fn launch_patch_installer(source: &Path, game_root: &Path) -> Result<(), String> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (source, game_root);
        Err("Unsupported platform.".to_string())
    }
    #[cfg(target_os = "windows")]
    {
        match std::process::Command::new(source)
            .current_dir(game_root)
            .spawn()
        {
            Ok(mut child) => {
                let status = poll_child_exit(&mut child, PATCH_INSTALLER_BUDGET)?;
                installer_exit_result(status)
            }
            Err(error) if crate::core::elevation::is_elevation_required_io_error(&error) => {
                crate::desk_log_info!(
                    "crack",
                    "Patch installer {} requires elevation; requesting UAC",
                    source.display()
                );
                match crate::core::elevation::run_elevated(
                    source,
                    "",
                    Some(game_root),
                    false,
                    Some(PATCH_INSTALLER_BUDGET),
                ) {
                    Ok(0) => Ok(()),
                    Ok(code) => Err(format!("Patch installer exited with code {code}.")),
                    Err(crate::core::elevation::ElevationError::Cancelled) => {
                        Err("Patch installer elevation was cancelled.".to_string())
                    }
                    Err(crate::core::elevation::ElevationError::TimedOut(budget)) => {
                        Err(format!("patch installer did not exit within {budget:?}"))
                    }
                    Err(crate::core::elevation::ElevationError::Failed(msg)) => {
                        Err(format!("failed to launch {}: {msg}", source.display()))
                    }
                }
            }
            Err(error) => Err(format!("failed to launch {}: {error}", source.display())),
        }
    }
}

/// Maximum time a VN patch installer may run before the pipeline gives up.
#[cfg(target_os = "windows")]
const PATCH_INSTALLER_BUDGET: Duration = Duration::from_secs(180);

/// Interval between two liveness probes of the installer process.
#[cfg(target_os = "windows")]
const PATCH_INSTALLER_POLL: Duration = Duration::from_millis(50);

/// Waits for `child` to exit, polling until `budget` elapses.
///
/// The child keeps running when the budget runs out: the user may still be
/// working in the installer window, and killing it could leave the game half
/// patched.
#[cfg(target_os = "windows")]
pub(crate) fn poll_child_exit(child: &mut Child, budget: Duration) -> Result<ExitStatus, String> {
    let deadline = Instant::now() + budget;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => return Err(format!("failed to wait for the patch installer: {error}")),
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(format!("patch installer did not exit within {budget:?}"));
        }
        thread::sleep(PATCH_INSTALLER_POLL.min(deadline - now));
    }
}

/// Translate an installer's process status into the pipeline outcome.
#[cfg(target_os = "windows")]
pub(crate) fn installer_exit_result(status: std::process::ExitStatus) -> Result<(), String> {
    if status.success() {
        Ok(())
    } else {
        Err(format!("patch installer exited with {status}"))
    }
}

/// Run the crack pipeline for the given sources against `game_root`.
pub fn apply_crack_pipeline(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
    sources: &[String],
    vn_patch_mode: bool,
) -> Result<CrackReport, String> {
    if sources.is_empty() {
        return Err("No crack files selected.".to_string());
    }

    let staging = archive::create_staging(app_id)?;
    apply_sources_in_staging(app_id, game_root, backup, sources, vn_patch_mode, &staging)
}

// Explicit staging keeps regression tests entirely inside their TempDir.
fn apply_sources_in_staging(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
    sources: &[String],
    vn_patch_mode: bool,
    staging: &Path,
) -> Result<CrackReport, String> {
    let mut report = CrackReport::default();

    // Ensure staging is cleaned up even when a source fails mid-way.
    let result = (|| -> Result<(), String> {
        for source in sources {
            report.sources += 1;
            let source_path = PathBuf::from(source.as_str());
            if !source_path.is_file() {
                return Err(format!("Crack file not found: {}", source_path.display()));
            }

            // When `vn_patch_mode` is ON and the source file is an executable (.exe),
            // it is staged as an archive by copying it to a temporary `.exe.zip`
            // file in the staging directory's parent folder, so archive extractors
            // (zip / 7z / rar) open and extract its contents automatically.
            let is_vn_exe = vn_patch_mode
                && source_path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false);

            if is_vn_exe {
                let temp_zip = staging.parent().unwrap_or(staging).join(format!(
                    "temp_vn_{}.exe.zip",
                    source_path
                        .file_name()
                        .map(|n| n.to_string_lossy())
                        .unwrap_or_default()
                ));
                std::fs::copy(&source_path, &temp_zip)
                    .map_err(|e| format!("Failed to stage VN patch .exe as .exe.zip: {e}"))?;
                let stage_res =
                    archive::stage_source(&temp_zip, staging, archive::DEFAULT_ARCHIVE_PASSWORDS);
                let _ = std::fs::remove_file(&temp_zip);

                if stage_res.is_err() {
                    crate::desk_log_info!("crack", "Opening VN .exe patch as archive failed (not a self-extracting archive). Launching installer executable: {}", source_path.display());
                    // If opening the `.exe` as an archive fails (it is not a self-extracting
                    // archive), the `.exe` is NOT copied into the game folder. Instead the
                    // executable patcher is launched with the current directory set to
                    // `game_root`. Only a successful exit counts as applied; a failed
                    // launch is reported and the remaining sources still run.
                    let name = source_path
                        .file_name()
                        .map(|n| n.to_string_lossy())
                        .unwrap_or_default();
                    match launch_patch_installer(&source_path, game_root) {
                        Ok(()) => {
                            report.applied += 1;
                            report
                                .files
                                .push(format!("(Launched patch installer: {name})"));
                        }
                        Err(err) => {
                            crate::desk_log_error!(
                                "crack",
                                "Launching VN patch installer {} failed: {}",
                                source_path.display(),
                                err
                            );
                            report
                                .failures
                                .push(format!("Patch installer failed: {name}: {err}"));
                        }
                    }
                    continue;
                }
            } else {
                archive::stage_source(&source_path, staging, archive::DEFAULT_ARCHIVE_PASSWORDS)?;
            }

            // Locate each staged file's destination inside the game and apply
            // (back up originals & crack files, write inventory, copy).
            let sub_report = apply::apply_staged_files(app_id, staging, game_root, backup)?;
            report.applied += sub_report.applied;
            report.replaced += sub_report.replaced;
            report.files.extend(sub_report.files);

            // Clear staged files before processing the next source.
            archive::clear_staging_contents(staging)?;
        }
        Ok(())
    })();

    // Best-effort cleanup regardless of success/error.
    let _ = archive::remove_staging(staging);

    result?;
    let _ = backup.clear_saved_crack();
    Ok(report)
}

/// Snapshot of a game's crack state derived from its backup folder and
/// recovery journal without mutating disk state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CrackStatus {
    pub has_applied_crack: bool,
}

/// Inspect crack state inside an already-opened `GameBackup`.
pub fn crack_status_in_backup(app_id: u32, backup: &GameBackup) -> CrackStatus {
    let has_applied_crack = match apply::active_tracked_paths(app_id, backup) {
        Ok(paths) => !paths.is_empty(),
        Err(err) => {
            crate::desk_log_warn!(
                "crack",
                "AppID {}: failed to inspect crack recovery state: {}",
                app_id,
                err
            );
            false
        }
    };
    CrackStatus { has_applied_crack }
}

/// Pure read of existing backup state for `app_id`; never creates folders.
pub fn crack_status(app_id: u32) -> CrackStatus {
    GameBackup::open_existing(app_id)
        .map(|backup| crack_status_in_backup(app_id, &backup))
        .unwrap_or_default()
}

/// Outcome of removing an applied crack and clearing any legacy saved backup.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CrackRemovalSummary {
    pub removed_from_game: usize,
    pub removed_from_backup: usize,
    pub missing_original_backups: Vec<PathBuf>,
}

/// Revert every game file listed in the crack inventory and then delete the
/// saved crack backup under `backup/crack/`.
///
/// Ordering invariant: `backup/crack/` is cleared only after the game folder
/// cleanup succeeds, so a failed removal preserves recovery bytes. Originals
/// under `backup/original/` remain immutable. When an original backup file is
/// missing or altered, the cracked file is still deleted and reported in
/// `missing_original_backups` so the UI can ask the user to verify game files.
pub fn remove_applied_crack_from_game(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
) -> Result<CrackRemovalSummary, String> {
    let mut outcome = apply::CrackRemovalOutcome::default();
    if let Err(err) = apply::remove_applied_crack_files_into(
        app_id,
        game_root,
        backup,
        apply::CrackCleanupPolicy::Strict,
        &mut outcome,
    ) {
        crate::desk_log_warn!(
            "crack",
            "AppID {}: game restore failed; keeping saved crack backup intact ({})",
            app_id,
            err
        );
        return Err(err);
    }
    let removed_from_game = outcome.total_removed();
    let missing_original_backups = outcome.missing_original_backups;
    let removed_from_backup = backup.clear_saved_crack()?;
    if !missing_original_backups.is_empty() {
        crate::desk_log_warn!(
            "crack",
            "AppID {}: removed crack with {} missing original backup(s); user should verify game files",
            app_id,
            missing_original_backups.len()
        );
    }
    crate::desk_log_info!(
        "crack",
        "AppID {}: removed crack ({} game file(s), {} backup file(s))",
        app_id,
        removed_from_game,
        removed_from_backup
    );
    Ok(CrackRemovalSummary {
        removed_from_game,
        removed_from_backup,
        missing_original_backups,
    })
}

/// Result of attempting tracked crack restoration during online conflict cleanup.
#[derive(Debug, Default)]
pub(crate) struct OnlineConflictCrackCleanup {
    pub restored: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub skipped_unrecognized: Vec<(String, PathBuf, String)>,
    pub protected_originals: Vec<PathBuf>,
    pub ran: bool,
    pub failed: bool,
}

/// Restores tracked online-fix.me crack files and reports verified originals
/// that heuristic cleanup must preserve.
pub(crate) fn cleanup_for_online_conflict<F>(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
    is_ofme_path: F,
) -> OnlineConflictCrackCleanup
where
    F: Fn(&Path) -> bool,
{
    let mut tracked_outcome = apply::CrackRemovalOutcome::default();
    let mut result = OnlineConflictCrackCleanup::default();

    match apply::active_tracked_paths(app_id, backup) {
        Ok(active_paths) if !active_paths.is_empty() => {
            let tracked_is_ofme = active_paths
                .iter()
                .any(|rel| is_ofme_path(&game_root.join(rel)));
            if tracked_is_ofme {
                result.ran = true;
                crate::desk_log_info!(
                    "online",
                    "AppID {}: clean_online_conflicts running tracked crack removal for {} active file(s)",
                    app_id,
                    active_paths.len()
                );
                if let Err(err) = apply::remove_applied_crack_files_into(
                    app_id,
                    game_root,
                    backup,
                    apply::CrackCleanupPolicy::OnlineConflictCleanup,
                    &mut tracked_outcome,
                ) {
                    result.failed = true;
                    crate::desk_log_warn!(
                        "online",
                        "AppID {}: clean_online_conflicts tracked crack removal error ({}); falling back to heuristic cleanup (protected_originals={})",
                        app_id,
                        err,
                        tracked_outcome.verified_originals().len()
                    );
                } else if !tracked_outcome.skipped_unrecognized.is_empty() {
                    result.failed = true;
                    for (_rel, path, reason) in &tracked_outcome.skipped_unrecognized {
                        crate::desk_log_warn!(
                            "online",
                            "AppID {}: clean_online_conflicts skipped unrecognized tracked file {}: {}; falling back to heuristic cleanup",
                            app_id,
                            path.display(),
                            reason
                        );
                    }
                }
            } else {
                crate::desk_log_info!(
                    "online",
                    "AppID {}: clean_online_conflicts found {} active tracked crack file(s) with no OFME markers; leaving tracked crack untouched",
                    app_id,
                    active_paths.len()
                );
            }
        }
        Ok(_) => {
            crate::desk_log_info!(
                "online",
                "AppID {}: clean_online_conflicts: no active tracked crack files",
                app_id
            );
        }
        Err(err) => {
            crate::desk_log_warn!(
                "online",
                "AppID {}: clean_online_conflicts unreadable crack recovery state ({}); falling back to heuristic cleanup",
                app_id,
                err
            );
        }
    }

    let mut protected_originals = tracked_outcome.verified_originals();
    if let Ok(verified_on_disk) = apply::verified_original_paths_on_disk(app_id, game_root, backup)
    {
        protected_originals.extend(verified_on_disk);
    }

    result.restored = tracked_outcome.restored;
    result.deleted = tracked_outcome.deleted;
    result.skipped_unrecognized = tracked_outcome.skipped_unrecognized;
    result.protected_originals = protected_originals;
    result
}

/// Drops crack recovery entries that heuristic fallback deleted from disk so
/// stale active entries never poison subsequent cleanups.
pub(crate) fn clear_deleted_online_conflict_entries(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
    skipped_relatives: &[String],
) {
    if skipped_relatives.is_empty() {
        return;
    }
    match apply::clear_deleted_recovery_entries(app_id, game_root, backup, skipped_relatives) {
        Ok(cleared) if cleared > 0 => {
            crate::desk_log_info!(
                "online",
                "AppID {}: clean_online_conflicts cleared {} stale recovery entry(ies) removed by heuristic fallback",
                app_id,
                cleared
            );
        }
        Ok(_) => {}
        Err(err) => {
            crate::desk_log_warn!(
                "online",
                "AppID {}: clean_online_conflicts failed to clear stale recovery entries: {}",
                app_id,
                err
            );
        }
    }
}

/// Error shown when a crack is applied while UCOnline2 is active: the two
/// Spacewar stacks overwrite each other, so UCO2 must be turned off first.
pub const UCO2_ACTIVE_ERROR: &str =
    "UCO2 is active in this game folder. Disable UCO2 first, apply the crack, then \
     enable UCO2 again only if the crack is not online-fix.me.";

/// True when UCOnline2 files are present in the game folder.
pub fn has_active_uco2(game_root: &Path) -> bool {
    crate::online::foreign::scan(game_root).uco2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crack::recovery::applied_paths;
    use std::fs;
    const APP_ID: u32 = 424243;

    fn run(
        sources: &[(&str, &[u8])],
        fail_last: bool,
    ) -> (
        tempfile::TempDir,
        GameBackup,
        PathBuf,
        Result<CrackReport, String>,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let backup_root = temp.path().join("backup");
        for directory in ["lua", "original", "crack"] {
            fs::create_dir_all(backup_root.join(directory)).unwrap();
        }
        let backup = GameBackup::for_tests(backup_root);
        let game = temp.path().join("game");
        let staging = temp.path().join("stage");
        let input = temp.path().join("input");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&input).unwrap();
        fs::write(game.join("a.dll"), b"original a").unwrap();
        let mut paths = Vec::new();
        for (index, (name, bytes)) in sources.iter().enumerate() {
            let directory = input.join(index.to_string());
            fs::create_dir_all(&directory).unwrap();
            let path = directory.join(name);
            fs::write(&path, bytes).unwrap();
            paths.push(path.to_str().unwrap().to_string());
        }
        if fail_last {
            paths.push(input.join("missing.dll").to_str().unwrap().to_string());
        }
        let result = apply_sources_in_staging(APP_ID, &game, &backup, &paths, false, &staging);
        assert!(
            !staging.exists(),
            "only explicit temporary staging is cleaned"
        );
        (temp, backup, game, result)
    }

    #[test]
    fn multiple_disjoint_sources_are_all_in_the_removal_inventory() {
        let (_temp, backup, game, result) =
            run(&[("a.dll", b"patch a"), ("b.dll", b"patch b")], false);
        let report = result.unwrap();
        assert_eq!(report.sources, 2);
        assert_eq!(report.applied, 2);
        assert_eq!(
            applied_paths(&backup, APP_ID).unwrap(),
            vec!["a.dll", "b.dll"]
        );
        assert_eq!(
            remove_applied_crack_from_game(APP_ID, &game, &backup).unwrap(),
            CrackRemovalSummary {
                removed_from_game: 2,
                removed_from_backup: 0,
                missing_original_backups: Vec::new(),
            }
        );
        assert!(!backup.has_saved_crack());
        assert_eq!(
            std::fs::read(backup.original_dir().join("a.dll")).unwrap(),
            b"original a"
        );
        assert!(!backup.original_dir().join("b.dll").exists());
    }

    #[test]
    fn overlapping_sources_keep_original_and_apply_the_last_payload() {
        let (_temp, backup, game, result) =
            run(&[("a.dll", b"patch one"), ("a.dll", b"patch two")], false);
        assert_eq!(result.unwrap().applied, 2);
        assert_eq!(fs::read(game.join("a.dll")).unwrap(), b"patch two");
        assert_eq!(
            fs::read(backup.original_dir().join("a.dll")).unwrap(),
            b"original a"
        );
        assert_eq!(applied_paths(&backup, APP_ID).unwrap(), vec!["a.dll"]);
    }

    #[test]
    fn later_source_failure_leaves_a_complete_recoverable_prefix() {
        let (_temp, backup, game, result) = run(&[("a.dll", b"patch a")], true);
        assert!(result.is_err());
        assert_eq!(fs::read(game.join("a.dll")).unwrap(), b"patch a");
        assert_eq!(applied_paths(&backup, APP_ID).unwrap(), vec!["a.dll"]);
        assert_eq!(
            remove_applied_crack_from_game(APP_ID, &game, &backup).unwrap(),
            CrackRemovalSummary {
                removed_from_game: 1,
                removed_from_backup: 0,
                missing_original_backups: Vec::new(),
            }
        );
        assert!(!backup.has_saved_crack());
        assert_eq!(
            fs::read(backup.original_dir().join("a.dll")).unwrap(),
            b"original a"
        );
    }

    #[test]
    fn remove_preserves_recovery_state_when_game_restore_fails() {
        let (_temp, backup, game, result) = run(&[("a.dll", b"patch a")], false);
        assert!(result.is_ok());
        // Simulate a legacy saved crack remaining on disk.
        fs::create_dir_all(backup.crack_dir()).unwrap();
        fs::write(backup.crack_dir().join("a.dll"), b"patch a").unwrap();
        // Simulate a game update modifying the file outside AetherDesk.
        fs::write(game.join("a.dll"), b"unknown update bytes").unwrap();

        let err = remove_applied_crack_from_game(APP_ID, &game, &backup);
        assert!(err.is_err());
        assert!(backup.has_saved_crack());
        assert_eq!(
            fs::read(backup.crack_dir().join("a.dll")).unwrap(),
            b"patch a"
        );
    }

    #[test]
    fn remove_clears_leftover_legacy_backup_even_when_nothing_is_active_in_game() {
        let (_temp, backup, game, result) = run(&[("a.dll", b"patch a")], false);
        assert!(result.is_ok());
        fs::create_dir_all(backup.crack_dir()).unwrap();
        fs::write(backup.crack_dir().join("a.dll"), b"patch a").unwrap();
        assert_eq!(
            apply::remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        assert!(backup.has_saved_crack());

        assert_eq!(
            remove_applied_crack_from_game(APP_ID, &game, &backup).unwrap(),
            CrackRemovalSummary {
                removed_from_game: 0,
                removed_from_backup: 1,
                missing_original_backups: Vec::new(),
            }
        );
        assert!(!backup.has_saved_crack());
    }

    #[test]
    fn remove_clears_runtime_modified_crack_only_file() {
        let (_temp, backup, game, result) = run(
            &[
                ("a.dll", b"patch a"),
                ("OnlineFix.ini", b"[Main]\nLanguage=english\n"),
            ],
            false,
        );
        assert!(result.is_ok());

        // Simulate OnlineFix rewriting its own config file when the game launches.
        fs::write(
            game.join("OnlineFix.ini"),
            b"[Main]\nLanguage=italian\nPlayerName=Rag\n",
        )
        .unwrap();

        assert_eq!(
            remove_applied_crack_from_game(APP_ID, &game, &backup).unwrap(),
            CrackRemovalSummary {
                removed_from_game: 2,
                removed_from_backup: 0,
                missing_original_backups: Vec::new(),
            }
        );
        assert!(!game.join("OnlineFix.ini").exists());
        assert_eq!(fs::read(game.join("a.dll")).unwrap(), b"original a");
        assert!(!backup.has_saved_crack());
    }

    #[test]
    fn remove_deletes_cracked_file_and_reports_missing_original() {
        let (_temp, backup, game, result) = run(&[("a.dll", b"patch a")], false);
        assert!(result.is_ok());
        fs::remove_file(backup.original_dir().join("a.dll")).unwrap();

        let summary = remove_applied_crack_from_game(APP_ID, &game, &backup).unwrap();
        assert_eq!(
            summary,
            CrackRemovalSummary {
                removed_from_game: 1,
                removed_from_backup: 0,
                missing_original_backups: vec![game.join("a.dll")],
            }
        );
        assert!(!game.join("a.dll").exists());
        assert!(!backup.has_saved_crack());
    }

    #[test]
    fn apply_clears_legacy_saved_crack_folder() {
        let temp = tempfile::tempdir().unwrap();
        let backup_root = temp.path().join("backup");
        fs::create_dir_all(backup_root.join("crack")).unwrap();
        fs::write(backup_root.join("crack").join("old.dll"), b"old").unwrap();
        fs::create_dir_all(backup_root.join("original")).unwrap();
        let backup = GameBackup::for_tests(backup_root);
        let game = temp.path().join("game");
        let input = temp.path().join("input");
        let staging = temp.path().join("staging");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&staging).unwrap();
        let source = input.join("a.dll");
        fs::write(&source, b"patch a").unwrap();
        let sources = vec![source.to_str().unwrap().to_string()];

        apply_sources_in_staging(APP_ID, &game, &backup, &sources, false, &staging).unwrap();
        assert!(!backup.has_saved_crack());
    }

    #[test]
    fn uco2_files_are_reported_as_active() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game");
        fs::create_dir_all(&game).unwrap();

        assert!(!has_active_uco2(&game));

        fs::write(game.join("union-crax.ini"), b"[Settings]").unwrap();
        assert!(has_active_uco2(&game));
    }

    #[test]
    fn crack_status_reports_clean_applied_legacy_and_corrupt_states() {
        // S0: clean backup (no recovery state, no legacy crack).
        let temp = tempfile::tempdir().unwrap();
        let backup_root = temp.path().join("backup");
        for directory in ["lua", "original"] {
            fs::create_dir_all(backup_root.join(directory)).unwrap();
        }
        let clean = GameBackup::for_tests(backup_root);
        assert_eq!(
            crack_status_in_backup(APP_ID, &clean),
            CrackStatus {
                has_applied_crack: false,
            }
        );

        // S1: after applying a crack, has_applied_crack is true.
        let (_temp, backup, game, result) = run(&[("a.dll", b"patch a")], false);
        assert!(result.is_ok());
        assert_eq!(
            crack_status_in_backup(APP_ID, &backup),
            CrackStatus {
                has_applied_crack: true,
            }
        );

        // S2: recovery cleared after game-only restore reports false.
        apply::remove_applied_crack_files(APP_ID, &game, &backup).unwrap();
        assert_eq!(
            crack_status_in_backup(APP_ID, &backup),
            CrackStatus {
                has_applied_crack: false,
            }
        );

        // Legacy saved crack: no recovery journal file, only files under backup/crack/.
        let legacy_temp = tempfile::tempdir().unwrap();
        let legacy_root = legacy_temp.path().join("backup");
        fs::create_dir_all(legacy_root.join("crack")).unwrap();
        fs::write(legacy_root.join("crack").join("steam_api.dll"), b"legacy").unwrap();
        let legacy = GameBackup::for_tests(legacy_root);
        assert_eq!(
            crack_status_in_backup(APP_ID, &legacy),
            CrackStatus {
                has_applied_crack: true,
            }
        );

        // Corrupt recovery journal: never panics, reports false.
        fs::write(legacy.crack_recovery_path(APP_ID), b"{not valid json").unwrap();
        assert_eq!(
            crack_status_in_backup(APP_ID, &legacy),
            CrackStatus {
                has_applied_crack: false,
            }
        );
    }
}
