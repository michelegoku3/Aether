//! Heuristic and tracked cleanup for online-fix.me and UCOnline2 conflicts.

use super::revert::{remove_file_if_present, RESTORE_CHECKPOINT};
use crate::core::backup::GameBackup;
use crate::crack::{
    cleanup_for_online_conflict, clear_deleted_online_conflict_entries, OnlineConflictCrackCleanup,
};
use crate::online::deploy::backup_dir_for;
use crate::online::state::OnlineStateStore;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const VERIFY_INTEGRITY_STEPS: &str =
    "Steam > Library > right-click the game > Properties > Installed Files > Verify integrity of \
     game files";

/// Removes the files UCOnline2 can put in a game, using detection for the
/// exact destinations and the marker scan for non-standard layouts.
pub(super) fn cleanup_orphaned_uco2(root: &Path) -> Result<Vec<PathBuf>, String> {
    let report = crate::online::foreign::scan(root);
    remove_targets(uco2_targets(root, &report))
}

/// Removes BOTH the online-fix.me crack files and the UCOnline2 files,
/// excluding any paths already verified as pristine originals on disk.
fn cleanup_online_files_excluding(
    app_id: u32,
    root: &Path,
    protected_originals: &HashSet<String>,
) -> Result<Vec<PathBuf>, String> {
    let report = crate::online::foreign::scan(root);
    let mut targets = uco2_targets(root, &report);
    targets.extend(report.files);
    targets.retain(|path| {
        if protected_originals.contains(&normalized_path_key(path)) {
            crate::desk_log_info!(
                "online",
                "AppID {}: heuristic cleanup preserving verified original {}",
                app_id,
                path.display()
            );
            false
        } else {
            true
        }
    });
    let removed = remove_targets(targets)?;
    for path in &removed {
        crate::desk_log_info!(
            "online",
            "AppID {}: heuristic cleanup deleted {}",
            app_id,
            path.display()
        );
    }
    Ok(removed)
}

fn format_path_list(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "none".to_string();
    }
    paths
        .iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn normalized_path_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        raw.replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw
    }
}

/// Files the UCOnline2 deployment owns: marker scan + the detected steam_api
/// destination + the overlay proxy target.
fn uco2_targets(root: &Path, report: &crate::online::foreign::ForeignOnlineReport) -> Vec<PathBuf> {
    let mut targets = report.uco2_files.clone();

    if let Ok(detection) = crate::online::detect::GameInspector::inspect(root) {
        if let Some(dir) = detection.steam_api_dir.as_deref() {
            targets.push(dir.join(detection.arch.steam_api_file_name()));
        }
        if let Ok(target) = crate::online::detect::overlay_target(&detection) {
            targets.push(target.path);
        }
    }

    targets
}

fn remove_targets(mut targets: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    targets.sort();
    targets.dedup();

    let mut removed = Vec::new();
    let mut parents = Vec::new();
    for path in targets {
        if !path.is_file() {
            continue;
        }
        fs::remove_file(&path).map_err(|e| format!("Remove {}: {e}", path.display()))?;
        if let Some(parent) = path.parent() {
            parents.push(parent.to_path_buf());
        }
        removed.push(path);
    }

    // Only the deployment's own `plugins/` dir: never a user data dir that
    // happens to share the name. `remove_dir` is a no-op unless it is empty.
    parents.sort();
    parents.dedup();
    for parent in parents {
        let is_plugins = parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("plugins"));
        if is_plugins {
            let _ = fs::remove_dir(&parent);
        }
    }

    Ok(removed)
}

pub(super) fn cleanup_warning(
    prefix: &str,
    removed: &[PathBuf],
    backup_dir: Option<&Path>,
) -> String {
    let mut message = format!(
        "{prefix} Some legitimate game files may also be removed. You can easily restore them by \
         verifying the game file integrity: {VERIFY_INTEGRITY_STEPS}."
    );
    if let Some(dir) = backup_dir {
        message.push_str(&format!(
            " Original backups were kept at {}.",
            dir.display()
        ));
    }
    if !removed.is_empty() {
        let names = removed
            .iter()
            .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
            .collect::<Vec<_>>()
            .join(", ");
        message.push_str(&format!(" Removed: {names}."));
    }
    message
}

/// Confirmation shown before the destructive "Clean" (OFME banner).
pub(crate) const CONFIRM_CLEAN_MESSAGE: &str =
    "Remove online-fix.me crack files? AetherDesk will delete the online-fix.me / SteamFix files \
     and any UCOnline2 files it detects in the game folder. Some legitimate game files may also be \
     removed: you can restore them by verifying the game file integrity.\n\nContinue?";

/// Journal-less cleanup from the OFME banner: when the OFME pack was applied
/// through AetherDesk's tracked crack pipeline, restore its backed-up originals
/// and delete its crack-only files first; then remove any remaining untracked
/// online-fix.me or UCOnline2 files (never deleting verified restored
/// originals). Clears UCO2 state and keeps backup originals and saved cracks.
///
/// Returns `(message, warning)`.
pub(crate) fn clean_online_conflicts(
    app_id: u32,
    backup_root: &Path,
    state_path: &Path,
    game_root: &Path,
) -> Result<(String, Option<String>), String> {
    let backup_dir = backup_dir_for(backup_root, app_id);
    let initial_report = crate::online::foreign::scan(game_root);
    crate::desk_log_info!(
        "online",
        "AppID {}: clean_online_conflicts scan at {}: ofme={} [{}], uco2={} [{}]",
        app_id,
        game_root.display(),
        initial_report.files.len(),
        format_path_list(&initial_report.files),
        initial_report.uco2_files.len(),
        format_path_list(&initial_report.uco2_files)
    );
    let initial_ofme_keys: HashSet<String> = initial_report
        .files
        .iter()
        .map(|p| normalized_path_key(p))
        .collect();

    let crack_backup = GameBackup::open_existing_in(backup_root, app_id);
    let tracked = if let Some(crack_backup) = crack_backup.as_ref() {
        cleanup_for_online_conflict(app_id, game_root, crack_backup, |full| {
            crate::online::foreign::named_is_ofme(full)
                || initial_ofme_keys.contains(&normalized_path_key(full))
        })
    } else {
        crate::desk_log_info!(
            "online",
            "AppID {}: clean_online_conflicts: no backup directory for tracked crack",
            app_id
        );
        OnlineConflictCrackCleanup::default()
    };

    let protected_originals: HashSet<String> = tracked
        .protected_originals
        .iter()
        .map(|p| normalized_path_key(p))
        .collect();

    let has_uco2_state = fs::read_to_string(state_path)
        .ok()
        .and_then(|content| serde_json::from_str::<OnlineStateStore>(&content).ok())
        .is_some_and(|store| store.get(app_id).is_some());
    let has_uco2_journal =
        backup_dir.join("journal.json").is_file() || backup_dir.join(RESTORE_CHECKPOINT).is_file();

    let post_report = crate::online::foreign::scan(game_root);
    let need_heuristic = !tracked.ran
        || tracked.failed
        || post_report.ofme
        || post_report.uco2
        || has_uco2_state
        || has_uco2_journal;

    let heuristic_removed = if need_heuristic {
        cleanup_online_files_excluding(app_id, game_root, &protected_originals)?
    } else {
        crate::desk_log_info!(
            "online",
            "AppID {}: clean_online_conflicts skipped heuristic cleanup (tracked crack restored cleanly, no remaining OFME/UCO2)",
            app_id
        );
        Vec::new()
    };

    if let Some(crack_backup) = crack_backup.as_ref() {
        let skipped_relatives: Vec<String> = tracked
            .skipped_unrecognized
            .iter()
            .map(|(rel, _, _)| rel.clone())
            .collect();
        clear_deleted_online_conflict_entries(app_id, game_root, crack_backup, &skipped_relatives);
    }

    clear_uco2_state_and_journal(app_id, state_path, &backup_dir)?;
    Ok(format_cleanup_outcome(
        app_id,
        &tracked,
        &heuristic_removed,
        &backup_dir,
    ))
}

fn clear_uco2_state_and_journal(
    app_id: u32,
    state_path: &Path,
    backup_dir: &Path,
) -> Result<(), String> {
    // UCO2 is gone: drop the record so the UI reports NotConfigured.
    match fs::read_to_string(state_path) {
        Ok(content) => {
            let mut store = serde_json::from_str::<OnlineStateStore>(&content).map_err(|err| {
                format!(
                    "Failed to parse online state {}: {err}",
                    state_path.display()
                )
            })?;
            if store.get(app_id).is_some() {
                store.remove(app_id, state_path)?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "Failed to read online state {}: {err}",
                state_path.display()
            ));
        }
    }
    // The journal can no longer be replayed (its files are gone); the original
    // backups stay on disk for manual recovery.
    remove_file_if_present(&backup_dir.join("journal.json"))?;
    remove_file_if_present(&backup_dir.join(RESTORE_CHECKPOINT))?;
    Ok(())
}

fn format_cleanup_outcome(
    app_id: u32,
    tracked: &OnlineConflictCrackCleanup,
    heuristic_removed: &[PathBuf],
    backup_dir: &Path,
) -> (String, Option<String>) {
    let restored_count = tracked.restored.len();
    let total_deleted = tracked.deleted.len() + heuristic_removed.len();
    crate::desk_log_info!(
        "online",
        "AppID {}: clean_online_conflicts summary: tracked_deleted={}, tracked_restored={}, heuristic_deleted={}, verify_warning={}",
        app_id,
        tracked.deleted.len(),
        restored_count,
        heuristic_removed.len(),
        !heuristic_removed.is_empty()
    );

    if restored_count == 0 && total_deleted == 0 {
        return (
            "No online-fix.me or UCOnline2 files were found in the game folder.".into(),
            None,
        );
    }

    if heuristic_removed.is_empty() {
        let message = if restored_count > 0 {
            format!(
                "Removed {} online-fix.me file(s) and restored {} original file(s) from backup.",
                total_deleted, restored_count
            )
        } else {
            format!(
                "Removed {} online-fix.me file(s) from the game folder.",
                total_deleted
            )
        };
        return (message, None);
    }

    let warning = cleanup_warning(
        "Crack and UCOnline2 files were removed.",
        heuristic_removed,
        backup_dir.exists().then_some(backup_dir),
    );
    let message = if restored_count > 0 {
        format!(
            "Removed {} online-fix.me / UCOnline2 file(s) and restored {} original file(s) from backup.",
            total_deleted, restored_count
        )
    } else {
        format!(
            "Removed {} online-fix.me / UCOnline2 file(s) from the game folder.",
            total_deleted
        )
    };
    (message, Some(warning))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crack::active_tracked_paths;
    use crate::online::deploy::backup_dir_for;

    /// Game with both an online-fix.me crack and a UCOnline2 deploy on disk.
    fn mixed_online_fixture(root: &Path) {
        fs::create_dir_all(root.join("MyGame_Data/Managed")).unwrap();
        fs::create_dir_all(root.join("MyGame_Data/Plugins/x86_64")).unwrap();
        fs::create_dir_all(root.join("plugins")).unwrap();
        fs::write(root.join("MyGame.exe"), b"MZfake").unwrap();
        fs::write(root.join("MyGame_Data/Managed/Assembly-CSharp.dll"), b"asm").unwrap();
        fs::write(
            root.join("MyGame_Data/Plugins/x86_64/steam_api64.dll"),
            b"uco2-x64",
        )
        .unwrap();
        fs::write(root.join("union-crax.ini"), b"[Settings]").unwrap();
        fs::write(root.join("plugins/photon_universal.dll"), b"photon").unwrap();
        fs::write(root.join("version.dll"), b"overlay").unwrap();
        fs::write(root.join("OnlineFix.ini"), b"[fix]").unwrap();
        fs::write(root.join("OnlineFix64.dll"), b"ofme").unwrap();
        fs::write(root.join("dlllist.txt"), b"list").unwrap();
        fs::write(root.join("plugins/original.dll"), b"original").unwrap();
    }

    #[test]
    fn clean_online_conflicts_removes_uco2_and_ofme_but_keeps_legit_and_backups() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        mixed_online_fixture(&game_root);
        let backup_root = temp.path().join("backup");
        let backup_dir = backup_dir_for(&backup_root, 4242);
        fs::create_dir_all(backup_dir.join("original")).unwrap();
        fs::write(backup_dir.join("original/steam_api64.dll"), b"original-dll").unwrap();
        let state_path = temp.path().join("state.json");

        let (message, warning) =
            clean_online_conflicts(4242, &backup_root, &state_path, &game_root).unwrap();

        assert!(message.contains("Removed"), "got: {message}");
        assert!(warning.is_some(), "verify-integrity warning expected");
        // Both stacks are gone.
        assert!(!game_root.join("union-crax.ini").exists());
        assert!(!game_root.join("plugins/photon_universal.dll").exists());
        assert!(!game_root.join("version.dll").exists());
        assert!(!game_root
            .join("MyGame_Data/Plugins/x86_64/steam_api64.dll")
            .exists());
        assert!(!game_root.join("OnlineFix.ini").exists());
        assert!(!game_root.join("OnlineFix64.dll").exists());
        assert!(!game_root.join("dlllist.txt").exists());
        // Legit files and the backup originals survive.
        assert!(game_root.join("MyGame.exe").is_file());
        assert!(game_root.join("plugins/original.dll").is_file());
        assert!(backup_dir.join("original/steam_api64.dll").is_file());
    }

    #[test]
    fn clean_online_conflicts_reports_a_noop_when_nothing_is_detected() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        fs::create_dir_all(&game_root).unwrap();
        fs::write(game_root.join("Game.exe"), b"MZ").unwrap();
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");

        let (message, warning) =
            clean_online_conflicts(4242, &backup_root, &state_path, &game_root).unwrap();

        assert!(message.contains("No "), "got: {message}");
        assert!(warning.is_none());
    }

    fn setup_big_walk_game(game_root: &Path) {
        fs::create_dir_all(game_root.join("Big Walk_Data/Managed")).unwrap();
        fs::create_dir_all(game_root.join("Big Walk_Data/Plugins/x86_64")).unwrap();
        fs::write(game_root.join("BigWalk.exe"), b"MZorig").unwrap();
        fs::write(
            game_root.join("Big Walk_Data/Managed/Assembly-CSharp.dll"),
            b"asm",
        )
        .unwrap();
        fs::write(
            game_root.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll"),
            b"orig-steam",
        )
        .unwrap();
        fs::write(
            game_root.join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll"),
            b"orig-eos",
        )
        .unwrap();
    }

    fn stage_big_walk_ofme(staging: &Path) {
        fs::create_dir_all(staging.join("Big Walk_Data/Plugins/x86_64")).unwrap();
        fs::write(
            staging.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll"),
            b"ofme-steam",
        )
        .unwrap();
        fs::write(
            staging.join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll"),
            b"ofme-eos",
        )
        .unwrap();
        fs::write(
            staging.join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of"),
            b"ofme-eos-of",
        )
        .unwrap();
        fs::write(staging.join("OnlineFix.ini"), b"[Main]").unwrap();
        fs::write(staging.join("OnlineFix.url"), b"[InternetShortcut]").unwrap();
        fs::write(staging.join("OnlineFix64.dll"), b"ofme-core").unwrap();
        fs::write(staging.join("SteamOverlay64.dll"), b"ofme-overlay").unwrap();
        fs::write(staging.join("dlllist.txt"), b"OnlineFix64.dll").unwrap();
        fs::write(staging.join("winmm.dll"), b"ofme-winmm").unwrap();
    }

    #[test]
    fn clean_online_conflicts_restores_tracked_ofme_crack_originals() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        let staging = temp.path().join("staging");
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        setup_big_walk_game(&game_root);
        stage_big_walk_ofme(&staging);

        let app_backup_dir = backup_root.join("1478500");
        for sub in ["lua", "original", "crack"] {
            fs::create_dir_all(app_backup_dir.join(sub)).unwrap();
        }
        let backup = crate::core::backup::GameBackup::for_tests(app_backup_dir.clone());
        crate::crack::apply_staged_files(1478500, &staging, &game_root, &backup).unwrap();

        let (message, warning) =
            clean_online_conflicts(1478500, &backup_root, &state_path, &game_root).unwrap();

        assert!(
            message.contains("restored 2"),
            "expected restore summary, got: {message}"
        );
        assert!(
            warning.is_none(),
            "clean backup restore should not emit verify-integrity warning: {warning:?}"
        );
        // All 7 crack-only files removed.
        for rel in [
            "OnlineFix.ini",
            "OnlineFix.url",
            "OnlineFix64.dll",
            "SteamOverlay64.dll",
            "dlllist.txt",
            "winmm.dll",
            "Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of",
        ] {
            assert!(!game_root.join(rel).exists(), "{rel} should be removed");
        }
        // Both replaced originals restored verbatim.
        assert_eq!(
            fs::read(game_root.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll")).unwrap(),
            b"orig-steam"
        );
        assert_eq!(
            fs::read(game_root.join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll"))
                .unwrap(),
            b"orig-eos"
        );
        // Crack bytes are never duplicated into backup/<appId>/crack/.
        assert!(!app_backup_dir.join("crack/OnlineFix64.dll").exists());
    }

    #[test]
    fn clean_online_conflicts_falls_back_to_heuristic_when_tracked_crack_is_dirty() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        let staging = temp.path().join("staging");
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        setup_big_walk_game(&game_root);
        stage_big_walk_ofme(&staging);

        let app_backup_dir = backup_root.join("1478500");
        for sub in ["lua", "original", "crack"] {
            fs::create_dir_all(app_backup_dir.join(sub)).unwrap();
        }
        let backup = crate::core::backup::GameBackup::for_tests(app_backup_dir);
        crate::crack::apply_staged_files(1478500, &staging, &game_root, &backup).unwrap();

        // Simulate external overwrite of steam_api64.dll after apply_crack.
        fs::write(
            game_root.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll"),
            b"external-dirty-bytes",
        )
        .unwrap();

        let (_message, warning) =
            clean_online_conflicts(1478500, &backup_root, &state_path, &game_root).unwrap();

        assert!(
            warning.is_some(),
            "heuristic fallback must emit verify-integrity warning"
        );
        // EOSSDK was restored before hitting dirty steam_api64.dll and must stay protected.
        assert_eq!(
            fs::read(game_root.join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll"))
                .unwrap(),
            b"orig-eos"
        );
        // Dirty steam_api64.dll and all OFME markers are cleaned by fallback.
        assert!(!game_root
            .join("Big Walk_Data/Plugins/x86_64/steam_api64.dll")
            .exists());
        assert!(!game_root
            .join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of")
            .exists());
        assert!(!game_root.join("OnlineFix64.dll").exists());
        assert!(!game_root.join("winmm.dll").exists());
    }

    #[test]
    fn clean_online_conflicts_leaves_non_ofme_tracked_crack_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        let staging = temp.path().join("staging");
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        fs::create_dir_all(&game_root).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(game_root.join("Game.exe"), b"MZorig").unwrap();
        fs::write(staging.join("Game.exe"), b"MZpatched").unwrap();
        fs::write(staging.join("patch.xp3"), b"vn-patch").unwrap();

        let app_backup_dir = backup_root.join("9999");
        for sub in ["lua", "original", "crack"] {
            fs::create_dir_all(app_backup_dir.join(sub)).unwrap();
        }
        let backup = crate::core::backup::GameBackup::for_tests(app_backup_dir);
        crate::crack::apply_staged_files(9999, &staging, &game_root, &backup).unwrap();

        // Manually drop OFME on top of the non-OFME crack.
        fs::write(game_root.join("OnlineFix64.dll"), b"ofme").unwrap();
        fs::write(game_root.join("OnlineFix.ini"), b"[Main]").unwrap();

        let (_message, warning) =
            clean_online_conflicts(9999, &backup_root, &state_path, &game_root).unwrap();

        assert!(warning.is_some());
        assert!(!game_root.join("OnlineFix64.dll").exists());
        assert!(!game_root.join("OnlineFix.ini").exists());
        // Tracked non-OFME crack files remain untouched.
        assert_eq!(fs::read(game_root.join("Game.exe")).unwrap(), b"MZpatched");
        assert_eq!(fs::read(game_root.join("patch.xp3")).unwrap(), b"vn-patch");
    }

    #[test]
    fn clean_online_conflicts_removes_manual_ofme_eos_of_wrapper_without_backup() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        setup_big_walk_game(&game_root);
        // Overwrite with OFME manually (no crack backup / recovery state).
        stage_big_walk_ofme(&game_root);

        let (_message, warning) =
            clean_online_conflicts(1478500, &backup_root, &state_path, &game_root).unwrap();

        assert!(warning.is_some());
        for rel in [
            "OnlineFix.ini",
            "OnlineFix.url",
            "OnlineFix64.dll",
            "SteamOverlay64.dll",
            "dlllist.txt",
            "winmm.dll",
            "Big Walk_Data/Plugins/x86_64/steam_api64.dll",
            "Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll",
            "Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of",
        ] {
            assert!(!game_root.join(rel).exists(), "{rel} should be removed");
        }
        assert!(game_root.join("BigWalk.exe").is_file());
        assert!(game_root
            .join("Big Walk_Data/Managed/Assembly-CSharp.dll")
            .is_file());
    }

    #[test]
    fn clean_online_conflicts_deletes_runtime_modified_ofme_ini_without_warning() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        let staging = temp.path().join("staging");
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        setup_big_walk_game(&game_root);
        stage_big_walk_ofme(&staging);

        let app_backup_dir = backup_root.join("1478500");
        for sub in ["lua", "original", "crack"] {
            fs::create_dir_all(app_backup_dir.join(sub)).unwrap();
        }
        let backup = crate::core::backup::GameBackup::for_tests(app_backup_dir);
        crate::crack::apply_staged_files(1478500, &staging, &game_root, &backup).unwrap();

        // Simulate OFME rewriting OnlineFix.ini when the game launches.
        fs::write(
            game_root.join("OnlineFix.ini"),
            b"[Main]\nLanguage=english\nPlayerName=Yens\n",
        )
        .unwrap();

        let (message, warning) =
            clean_online_conflicts(1478500, &backup_root, &state_path, &game_root).unwrap();

        assert!(
            message.contains("restored 2"),
            "expected full restore summary, got: {message}"
        );
        assert!(
            warning.is_none(),
            "runtime-edited OnlineFix.ini should not force heuristic fallback: {warning:?}"
        );
        for rel in [
            "OnlineFix.ini",
            "OnlineFix.url",
            "OnlineFix64.dll",
            "SteamOverlay64.dll",
            "dlllist.txt",
            "winmm.dll",
            "Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of",
        ] {
            assert!(!game_root.join(rel).exists(), "{rel} should be deleted");
        }
        assert_eq!(
            fs::read(game_root.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll")).unwrap(),
            b"orig-steam"
        );
        assert_eq!(
            fs::read(game_root.join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll"))
                .unwrap(),
            b"orig-eos"
        );
        assert!(
            active_tracked_paths(1478500, &backup).unwrap().is_empty(),
            "recovery inventory must have no active entries left"
        );
    }

    #[test]
    fn clean_online_conflicts_clears_stale_recovery_entries_after_dirty_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        let staging = temp.path().join("staging");
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        setup_big_walk_game(&game_root);
        stage_big_walk_ofme(&staging);

        let app_backup_dir = backup_root.join("1478500");
        for sub in ["lua", "original", "crack"] {
            fs::create_dir_all(app_backup_dir.join(sub)).unwrap();
        }
        let backup = crate::core::backup::GameBackup::for_tests(app_backup_dir);
        crate::crack::apply_staged_files(1478500, &staging, &game_root, &backup).unwrap();

        // Dirty steam_api64.dll (replaced original) + runtime-edited OnlineFix.ini.
        fs::write(
            game_root.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll"),
            b"external-dirty-bytes",
        )
        .unwrap();
        fs::write(game_root.join("OnlineFix.ini"), b"[Main]\nEdited=1\n").unwrap();

        let (_message, warning) =
            clean_online_conflicts(1478500, &backup_root, &state_path, &game_root).unwrap();

        assert!(warning.is_some());
        assert_eq!(
            fs::read(game_root.join("Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll"))
                .unwrap(),
            b"orig-eos"
        );
        assert!(!game_root
            .join("Big Walk_Data/Plugins/x86_64/steam_api64.dll")
            .exists());
        assert!(!game_root.join("OnlineFix.ini").exists());
        assert!(!game_root.join("winmm.dll").exists());
        assert!(
            active_tracked_paths(1478500, &backup).unwrap().is_empty(),
            "heuristic-deleted entries must be cleared from crack recovery state"
        );
    }

    #[test]
    fn clean_online_conflicts_preserves_verified_original_steam_api_on_manual_ofme_drop() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        let staging = temp.path().join("staging");
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        setup_big_walk_game(&game_root);
        stage_big_walk_ofme(&staging);

        let app_backup_dir = backup_root.join("1478500");
        for sub in ["lua", "original", "crack"] {
            fs::create_dir_all(app_backup_dir.join(sub)).unwrap();
        }
        let backup = crate::core::backup::GameBackup::for_tests(app_backup_dir);
        crate::crack::apply_staged_files(1478500, &staging, &game_root, &backup).unwrap();
        // Clean once so recovery has recorded original_sha256 but 0 active entries.
        clean_online_conflicts(1478500, &backup_root, &state_path, &game_root).unwrap();

        // Manually drop only OnlineFix.ini + OnlineFix64.dll without touching steam_api64.dll.
        fs::write(game_root.join("OnlineFix.ini"), b"[Main]").unwrap();
        fs::write(game_root.join("OnlineFix64.dll"), b"ofme").unwrap();

        let (_message, _warning) =
            clean_online_conflicts(1478500, &backup_root, &state_path, &game_root).unwrap();

        assert!(!game_root.join("OnlineFix.ini").exists());
        assert!(!game_root.join("OnlineFix64.dll").exists());
        assert_eq!(
            fs::read(game_root.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll")).unwrap(),
            b"orig-steam",
            "pristine steam_api64.dll matching verified backup original must be preserved"
        );
    }
}
