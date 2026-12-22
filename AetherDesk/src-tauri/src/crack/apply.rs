// Applying crack files with immutable originals and recoverable per-file commits.
// A private sidecar records original absence and applied/pending hashes across
// all sources.

use crate::core::backup::GameBackup;
use crate::crack::locate;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::hashing::{hash_file, optional_hash};
use super::io::{atomic_copy, collect_files, remove_empty_parents};
use super::paths::{check_backup_scope, game_relative_path, normalized_relative};
use super::recovery::{
    known_content, load_recovery, save_recovery, verify_original, RecoveryFile, RecoveryInventory,
};

#[derive(Debug, Default)]
pub struct ApplyReport {
    pub applied: usize,
    pub replaced: usize,
    pub files: Vec<String>,
}

pub fn apply_staged_files(
    app_id: u32,
    staging: &Path,
    game_root: &Path,
    backup: &GameBackup,
) -> Result<ApplyReport, String> {
    let staged = collect_files(staging)?;
    if staged.is_empty() {
        return Err("No crack files found in the selected archive.".into());
    }
    check_backup_scope(game_root, backup)?;
    if fs::canonicalize(staging)
        .map_err(|e| e.to_string())?
        .starts_with(fs::canonicalize(game_root).map_err(|e| e.to_string())?)
    {
        return Err(
            "Could not apply the crack because the temporary folder is inside the game folder."
                .into(),
        );
    }
    let mut inventory = load_recovery(backup, app_id)?;
    let mut report = ApplyReport::default();
    let staged_rels: Vec<PathBuf> = staged
        .iter()
        .map(|path| {
            path.strip_prefix(staging)
                .map(Path::to_path_buf)
                .map_err(|e| e.to_string())
        })
        .collect::<Result<_, _>>()?;
    let resolution = locate::resolve_staged_targets(&staged_rels, game_root);
    crate::desk_log_info!(
        "crack",
        "AppID {}: planned {} staged file(s) using {} (game_root={}, content_root={})",
        app_id,
        staged_rels.len(),
        resolution.strategy,
        game_root.display(),
        resolution.content_root.display()
    );

    // Order anchored entries ahead of fallback entries so a stray file outside
    // the crack root can never overwrite a colliding file inside the anchor.
    let mut ordered_indices: Vec<usize> = (0..resolution.entries.len()).collect();
    ordered_indices.sort_by_key(|&idx| !resolution.entries[idx].within_anchor);

    let mut seen_targets: HashSet<String> = HashSet::new();
    let mut planned: Vec<(&PathBuf, PathBuf, String)> = Vec::new();
    for idx in ordered_indices {
        let source = &staged[idx];
        let entry = &resolution.entries[idx];
        for target in &entry.targets {
            let relative = recorded_casing(
                game_relative_path(target, game_root)?,
                game_root,
                &inventory,
            );
            let collision_key = if cfg!(windows) {
                relative.to_lowercase()
            } else {
                relative.clone()
            };
            if !seen_targets.insert(collision_key) {
                crate::desk_log_warn!(
                    "crack",
                    "AppID {}: skipping colliding staged file {} -> {} (already claimed)",
                    app_id,
                    entry.archive_rel.display(),
                    relative
                );
                continue;
            }
            if !entry.within_anchor {
                crate::desk_log_info!(
                    "crack",
                    "AppID {}: staged file {} outside anchored prefix; fallback target {}",
                    app_id,
                    entry.archive_rel.display(),
                    relative
                );
            }
            let target = game_root.join(&relative);
            planned.push((source, target, relative));
        }
    }

    for (source, target, relative) in planned {
        apply_one(
            app_id,
            source,
            &target,
            &relative,
            backup,
            &mut inventory,
            &mut report,
        )?;
    }
    Ok(report)
}

pub fn reapply_saved_crack_files(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
) -> Result<ApplyReport, String> {
    check_backup_scope(game_root, backup)?;
    let saved = backup.list_saved_crack_files()?;
    if saved.is_empty() {
        return Err("No saved crack files found in the backup folder.".into());
    }
    let mut inventory = load_recovery(backup, app_id)?;
    let mut report = ApplyReport::default();
    for relative in saved {
        let relative = normalized_relative(&relative)?;
        let source = backup.crack_dir().join(&relative);
        let target = game_root.join(&relative);
        let relative = recorded_casing(
            game_relative_path(&target, game_root)?,
            game_root,
            &inventory,
        );
        let target = game_root.join(&relative);
        apply_one(
            app_id,
            &source,
            &target,
            &relative,
            backup,
            &mut inventory,
            &mut report,
        )?;
    }
    Ok(report)
}

fn apply_one(
    app_id: u32,
    source: &Path,
    target: &Path,
    relative: &str,
    backup: &GameBackup,
    inventory: &mut RecoveryInventory,
    report: &mut ApplyReport,
) -> Result<(), String> {
    let relative = normalized_relative(relative)?;
    let incoming = hash_file(source)?;
    let current = optional_hash(target)?;
    let original = backup.original_dir().join(&relative);
    if !inventory.files.contains_key(&relative) {
        let original_sha256 = match optional_hash(&original)? {
            Some(hash) => Some(hash),
            None => match &current {
                Some(hash) => {
                    atomic_copy(target, &original, hash, false)?;
                    Some(hash.clone())
                }
                None => None,
            },
        };
        inventory.files.insert(
            relative.clone(),
            RecoveryFile {
                had_original: original_sha256.is_some(),
                original_sha256,
                applied_sha256: None,
                pending_sha256: None,
            },
        );
    }
    let record = inventory.files.get_mut(&relative).expect("record inserted");
    verify_original(&original, record)?;
    if let Some(hash) = &current {
        if !known_content(record, hash) {
            let file_name = target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("A target file");
            crate::desk_log_warn!(
                "crack",
                "Crack target changed outside the recorded operation: {}; no overwrite",
                target.display()
            );
            return Err(format!(
                "{file_name} was modified since the last crack was applied (for example by a game update). Nothing was overwritten — remove the previous crack or verify game files first."
            ));
        }
        report.replaced += 1;
    }
    // Write ahead: a failed copy must leave enough ownership data for retry/removal.
    record.pending_sha256 = Some(incoming.clone());
    save_recovery(backup, app_id, inventory)?;

    let saved = backup.crack_dir().join(&relative);
    if source != saved.as_path() {
        atomic_copy(source, &saved, &incoming, true)?;
    }
    atomic_copy(source, target, &incoming, true)?;
    let record = inventory
        .files
        .get_mut(&relative)
        .expect("record remains present");
    record.applied_sha256 = Some(incoming);
    record.pending_sha256 = None;
    save_recovery(backup, app_id, inventory)?;
    report.applied += 1;
    report.files.push(relative);
    crate::desk_log_info!(
        "crack",
        "Applied crack file: {} -> {}",
        source.display(),
        target.display()
    );
    Ok(())
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CrackRemovalOutcome {
    pub restored: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub already_original: Vec<PathBuf>,
    pub skipped_unrecognized: Vec<(String, PathBuf, String)>,
    pub missing_original_backups: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrackCleanupPolicy {
    Strict,
    OnlineConflictCleanup,
}

impl CrackRemovalOutcome {
    pub(crate) fn total_removed(&self) -> usize {
        self.restored.len() + self.deleted.len()
    }

    pub(crate) fn verified_originals(&self) -> Vec<PathBuf> {
        self.restored
            .iter()
            .chain(self.already_original.iter())
            .cloned()
            .collect()
    }
}

/// Active or pending game-relative paths in the crack recovery inventory.
/// Returns empty without creating state files when no crack backup exists.
pub(crate) fn active_tracked_paths(
    app_id: u32,
    backup: &GameBackup,
) -> Result<Vec<String>, String> {
    if !backup.crack_recovery_path(app_id).is_file() && !backup.has_saved_crack() {
        return Ok(Vec::new());
    }
    let inventory = load_recovery(backup, app_id)?;
    Ok(inventory
        .files
        .iter()
        .filter(|(_, record)| record.applied_sha256.is_some() || record.pending_sha256.is_some())
        .map(|(relative, _)| relative.clone())
        .collect())
}

/// Clear active/pending markers in the crack recovery inventory for paths
/// that have already been removed from disk (e.g. by the heuristic fallback
/// in `clean_online_conflicts`), so stale entries never poison future runs.
pub(crate) fn clear_deleted_recovery_entries(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
    relatives: &[String],
) -> Result<usize, String> {
    if relatives.is_empty() || !backup.crack_recovery_path(app_id).is_file() {
        return Ok(0);
    }
    let mut inventory = load_recovery(backup, app_id)?;
    let mut cleared = 0;
    for relative in relatives {
        if game_root.join(relative).exists() {
            continue;
        }
        if let Some(record) = inventory.files.get_mut(relative) {
            if record.applied_sha256.is_some() || record.pending_sha256.is_some() {
                record.applied_sha256 = None;
                record.pending_sha256 = None;
                cleared += 1;
            }
        }
    }
    if cleared > 0 {
        save_recovery(backup, app_id, &inventory)?;
    }
    Ok(cleared)
}

/// Paths on disk whose current bytes match the verified `original_sha256`
/// recorded in the crack recovery inventory (even when no crack is active).
pub(crate) fn verified_original_paths_on_disk(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
) -> Result<Vec<PathBuf>, String> {
    if !backup.crack_recovery_path(app_id).is_file() && !backup.has_saved_crack() {
        return Ok(Vec::new());
    }
    let inventory = load_recovery(backup, app_id)?;
    let mut verified = Vec::new();
    for (relative, record) in &inventory.files {
        let Some(orig_hash) = record.original_sha256.as_deref() else {
            continue;
        };
        let target = game_root.join(relative);
        if optional_hash(&target)?.as_deref() == Some(orig_hash) {
            verified.push(target);
        }
    }
    Ok(verified)
}

/// Remove verified applied crack bytes: restore backed-up originals for
/// replaced game files and delete crack-only files (pruning empty parents).
/// Pristine originals in the backup remain immutable.
#[cfg(test)]
pub fn remove_applied_crack_files(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
) -> Result<usize, String> {
    let mut outcome = CrackRemovalOutcome::default();
    remove_applied_crack_files_into(
        app_id,
        game_root,
        backup,
        CrackCleanupPolicy::Strict,
        &mut outcome,
    )?;
    Ok(outcome.total_removed())
}

/// Detailed variant of [`remove_applied_crack_files`] that records each
/// completed restore/delete into `outcome` as it happens, so a caller falling
/// back after a partial error still knows which originals are now verified on
/// disk.
pub(crate) fn remove_applied_crack_files_into(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
    policy: CrackCleanupPolicy,
    outcome: &mut CrackRemovalOutcome,
) -> Result<(), String> {
    check_backup_scope(game_root, backup)?;
    let mut inventory = load_recovery(backup, app_id)?;
    let active: Vec<_> = inventory
        .files
        .iter()
        .filter(|(_, record)| record.applied_sha256.is_some() || record.pending_sha256.is_some())
        .map(|(relative, _)| relative.clone())
        .collect();
    for relative in active {
        let target = game_root.join(&relative);
        let _ = game_relative_path(&target, game_root)?;
        let record = inventory.files.get(&relative).expect("active record");
        let original = backup.original_dir().join(&relative);
        let original_backup_error = verify_original(&original, record).err();
        let mut drop_from_inventory = false;
        match optional_hash(&target)? {
            Some(current) => {
                if record.original_sha256.as_ref() == Some(&current) {
                    // Already matches the verified original (a pending commit
                    // failed before touching the live file, or an earlier
                    // restore completed before saving the cleared inventory).
                    outcome.already_original.push(target);
                } else if record.applied_sha256.as_ref() == Some(&current)
                    || record.pending_sha256.as_ref() == Some(&current)
                {
                    if let Some(original_hash) = record.original_sha256.as_deref() {
                        if let Some(err) = original_backup_error {
                            if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                                outcome.skipped_unrecognized.push((relative, target, err));
                                continue;
                            }
                            fs::remove_file(&target)
                                .map_err(|e| format!("Remove {}: {e}", target.display()))?;
                            remove_empty_parents(&target, game_root);
                            crate::desk_log_warn!(
                                "crack",
                                "AppID {}: deleted cracked file {} without restoring original ({})",
                                app_id,
                                target.display(),
                                err
                            );
                            outcome.deleted.push(target.clone());
                            outcome.missing_original_backups.push(target);
                            drop_from_inventory = true;
                        } else {
                            atomic_copy(&original, &target, original_hash, true)?;
                            crate::desk_log_info!(
                                "crack",
                                "AppID {}: restored original game file {}",
                                app_id,
                                target.display()
                            );
                            outcome.restored.push(target);
                        }
                    } else {
                        fs::remove_file(&target)
                            .map_err(|e| format!("Remove {}: {e}", target.display()))?;
                        remove_empty_parents(&target, game_root);
                        crate::desk_log_info!(
                            "crack",
                            "AppID {}: deleted crack-only file {}",
                            app_id,
                            target.display()
                        );
                        outcome.deleted.push(target);
                    }
                } else if !record.had_original {
                    // Crack-only files never belonged to the original game, and
                    // cracks/emulators routinely rewrite their own config files
                    // (e.g. `OnlineFix.ini`, `steam_emu.ini`) at runtime; deleting
                    // them is safe regardless of cleanup policy.
                    fs::remove_file(&target)
                        .map_err(|e| format!("Remove {}: {e}", target.display()))?;
                    remove_empty_parents(&target, game_root);
                    crate::desk_log_info!(
                        "crack",
                        "AppID {}: deleted runtime-modified crack-only file {}",
                        app_id,
                        target.display()
                    );
                    outcome.deleted.push(target);
                } else {
                    let reason = format!(
                        "Crack target {} has unrecognized bytes; recovery retained",
                        target.display()
                    );
                    if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                        outcome
                            .skipped_unrecognized
                            .push((relative, target, reason));
                        continue;
                    }
                    return Err(reason);
                }
            }
            None => {
                // Heal a missing replaced file from the verified original backup.
                if let Some(original_hash) = record.original_sha256.as_deref() {
                    if let Some(err) = original_backup_error {
                        if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                            outcome.skipped_unrecognized.push((relative, target, err));
                            continue;
                        }
                        crate::desk_log_warn!(
                            "crack",
                            "AppID {}: cannot heal missing original game file {} ({})",
                            app_id,
                            target.display(),
                            err
                        );
                        outcome.missing_original_backups.push(target);
                        drop_from_inventory = true;
                    } else {
                        atomic_copy(&original, &target, original_hash, true)?;
                        crate::desk_log_info!(
                            "crack",
                            "AppID {}: healed missing original game file from backup {}",
                            app_id,
                            target.display()
                        );
                        outcome.restored.push(target);
                    }
                }
            }
        }
        if drop_from_inventory {
            inventory.files.remove(&relative);
        } else {
            let record = inventory.files.get_mut(&relative).expect("active record");
            record.applied_sha256 = None;
            record.pending_sha256 = None;
        }
        save_recovery(backup, app_id, &inventory)?;
    }
    crate::desk_log_info!(
        "crack",
        "AppID {}: crack removal summary: {} restored, {} deleted, {} already original, {} skipped, {} missing original backup(s)",
        app_id,
        outcome.restored.len(),
        outcome.deleted.len(),
        outcome.already_original.len(),
        outcome.skipped_unrecognized.len(),
        outcome.missing_original_backups.len()
    );
    // Also repairs/clears a legacy inventory after an interrupted final save.
    save_recovery(backup, app_id, &inventory)?;
    Ok(())
}

fn recorded_casing(relative: String, game_root: &Path, inventory: &RecoveryInventory) -> String {
    if cfg!(windows) {
        if let Ok(identity) = fs::canonicalize(game_root.join(&relative)) {
            for recorded in inventory.files.keys() {
                if recorded.to_lowercase() == relative.to_lowercase()
                    && fs::canonicalize(game_root.join(recorded)).ok().as_ref() == Some(&identity)
                {
                    return recorded.clone();
                }
            }
        }
    }
    relative
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crack::recovery::applied_paths;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    const APP_ID: u32 = 424242;

    fn setup() -> (tempfile::TempDir, GameBackup, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("backup");
        for directory in ["lua", "original", "crack"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let game = temp.path().join("game");
        let staging = temp.path().join("stage");
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(temp.path().join("protected-sentinel.txt"), b"protected").unwrap();
        (temp, GameBackup::for_tests(root), game, staging)
    }

    /// Fails the final rename while keeping the file readable: Windows refuses
    /// to replace a read-only destination. The staging name is unique per
    /// write, so a failure injection cannot target it.
    #[cfg(windows)]
    fn block_replacement(path: &Path, blocked: bool) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(blocked);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn repeated_import_and_saved_reapply_keep_the_first_original() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("api.dll"), b"pristine").unwrap();
        fs::write(staging.join("api.dll"), b"patch one").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::write(staging.join("api.dll"), b"patch two").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        reapply_saved_crack_files(APP_ID, &game, &backup).unwrap();
        assert_eq!(
            fs::read(backup.original_dir().join("api.dll")).unwrap(),
            b"pristine"
        );
        assert_eq!(fs::read(game.join("api.dll")).unwrap(), b"patch two");
        assert_eq!(applied_paths(&backup, APP_ID).unwrap(), vec!["api.dll"]);
    }

    #[test]
    fn disjoint_imports_keep_complete_inventory_and_remove_all_applied_files() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("a.dll"), b"original a").unwrap();
        fs::write(game.join("b.dll"), b"original b").unwrap();
        fs::write(staging.join("a.dll"), b"patch a").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::remove_file(staging.join("a.dll")).unwrap();
        fs::write(staging.join("b.dll"), b"patch b").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert_eq!(
            applied_paths(&backup, APP_ID).unwrap(),
            vec!["a.dll", "b.dll"]
        );
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            2
        );
        assert_eq!(fs::read(game.join("a.dll")).unwrap(), b"original a");
        assert_eq!(fs::read(game.join("b.dll")).unwrap(), b"original b");
        assert_eq!(
            fs::read(backup.original_dir().join("a.dll")).unwrap(),
            b"original a"
        );
        assert_eq!(
            fs::read(backup.original_dir().join("b.dll")).unwrap(),
            b"original b"
        );
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            0
        );
    }

    #[test]
    fn originally_absent_file_never_becomes_an_original_on_reapply() {
        let (_temp, backup, game, staging) = setup();
        fs::write(staging.join("added.dll"), b"patch one").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::write(staging.join("added.dll"), b"patch two").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        reapply_saved_crack_files(APP_ID, &game, &backup).unwrap();
        assert!(!backup.original_dir().join("added.dll").exists());
        assert!(load_recovery(&backup, APP_ID).unwrap().files["added.dll"]
            .original_sha256
            .is_none());
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        reapply_saved_crack_files(APP_ID, &game, &backup).unwrap();
        assert!(!backup.original_dir().join("added.dll").exists());
        assert_eq!(fs::read(game.join("added.dll")).unwrap(), b"patch two");
    }

    #[test]
    fn unknown_live_edit_is_not_overwritten_or_removed() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("api.dll"), b"pristine").unwrap();
        fs::write(staging.join("api.dll"), b"patch").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::write(game.join("api.dll"), b"user edit sentinel").unwrap();
        assert!(apply_staged_files(APP_ID, &staging, &game, &backup).is_err());
        assert!(remove_applied_crack_files(APP_ID, &game, &backup).is_err());
        assert_eq!(
            fs::read(game.join("api.dll")).unwrap(),
            b"user edit sentinel"
        );
        assert_eq!(
            fs::read(backup.original_dir().join("api.dll")).unwrap(),
            b"pristine"
        );
        assert_eq!(applied_paths(&backup, APP_ID).unwrap(), vec!["api.dll"]);
    }

    #[test]
    fn failed_saved_copy_keeps_original_live_and_pending_removal_does_not_delete_it() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("api.dll"), b"pristine sentinel").unwrap();
        fs::write(staging.join("api.dll"), b"patch").unwrap();
        // A real rename failure, not a mock of the implementation.
        fs::create_dir(backup.crack_dir().join("api.dll")).unwrap();
        assert!(apply_staged_files(APP_ID, &staging, &game, &backup).is_err());
        assert_eq!(
            fs::read(game.join("api.dll")).unwrap(),
            b"pristine sentinel"
        );
        assert!(load_recovery(&backup, APP_ID).unwrap().files["api.dll"]
            .pending_sha256
            .is_some());
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            0
        );
        assert_eq!(
            fs::read(game.join("api.dll")).unwrap(),
            b"pristine sentinel"
        );
        assert_eq!(
            fs::read(backup.original_dir().join("api.dll")).unwrap(),
            b"pristine sentinel"
        );
        fs::remove_dir(backup.crack_dir().join("api.dll")).unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert_eq!(fs::read(game.join("api.dll")).unwrap(), b"patch");
    }

    #[cfg(windows)]
    #[test]
    fn recovery_save_failure_keeps_previous_prefix_and_does_not_delete_untouched_original() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("a.dll"), b"original a").unwrap();
        fs::write(staging.join("a.dll"), b"patch a").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::remove_file(staging.join("a.dll")).unwrap();
        fs::write(game.join("b.dll"), b"original b").unwrap();
        fs::write(staging.join("b.dll"), b"patch b").unwrap();
        let blocked = backup.crack_recovery_path(APP_ID);
        block_replacement(&blocked, true);
        assert!(apply_staged_files(APP_ID, &staging, &game, &backup).is_err());
        assert_eq!(fs::read(game.join("a.dll")).unwrap(), b"patch a");
        assert_eq!(fs::read(game.join("b.dll")).unwrap(), b"original b");
        assert_eq!(load_recovery(&backup, APP_ID).unwrap().files.len(), 1);
        block_replacement(&blocked, false);
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        assert_eq!(fs::read(game.join("b.dll")).unwrap(), b"original b");
        assert_eq!(
            fs::read(backup.original_dir().join("a.dll")).unwrap(),
            b"original a"
        );
    }

    #[test]
    fn immutable_publication_never_replaces_an_existing_original() {
        let (temp, _backup, _game, _staging) = setup();
        let source = temp.path().join("new.dll");
        let original = temp.path().join("original.dll");
        fs::write(&source, b"new patch").unwrap();
        fs::write(&original, b"first original").unwrap();
        assert!(atomic_copy(&source, &original, &hash_file(&source).unwrap(), false).is_err());
        assert_eq!(fs::read(&original).unwrap(), b"first original");
        assert!(fs::read_dir(temp.path()).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".aether-crack-")));
    }

    #[test]
    fn failed_atomic_publish_keeps_destination_sentinel_and_leaves_no_partial_live_file() {
        let (temp, _backup, _game, _staging) = setup();
        let source = temp.path().join("source.dll");
        let destination = temp.path().join("blocked.dll");
        fs::write(&source, b"complete patch").unwrap();
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("sentinel.txt"), b"keep me").unwrap();
        assert!(atomic_copy(&source, &destination, &hash_file(&source).unwrap(), true).is_err());
        assert_eq!(
            fs::read(destination.join("sentinel.txt")).unwrap(),
            b"keep me"
        );
        assert_eq!(
            fs::read(temp.path().join("protected-sentinel.txt")).unwrap(),
            b"protected"
        );
    }

    #[test]
    fn saved_files_without_recovery_state_are_rebuilt_before_a_new_import() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("a.dll"), b"old patch a").unwrap();
        fs::write(game.join("b.dll"), b"old patch b").unwrap();
        fs::write(backup.original_dir().join("a.dll"), b"original a").unwrap();
        fs::write(backup.crack_dir().join("a.dll"), b"old patch a").unwrap();
        fs::write(backup.crack_dir().join("b.dll"), b"old patch b").unwrap();
        fs::write(staging.join("c.dll"), b"new patch c").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert_eq!(
            applied_paths(&backup, APP_ID).unwrap(),
            vec!["a.dll", "b.dll", "c.dll"]
        );
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            3
        );
        assert_eq!(
            fs::read(backup.original_dir().join("a.dll")).unwrap(),
            b"original a"
        );
        assert!(!backup.original_dir().join("b.dll").exists());
    }

    #[test]
    fn flat_crack_still_replaces_all_matching_game_files() {
        let (_temp, backup, game, staging) = setup();
        for (directory, bytes) in [
            ("Binaries", b"original one".as_slice()),
            ("Engine", b"original two".as_slice()),
        ] {
            fs::create_dir_all(game.join(directory)).unwrap();
            fs::write(game.join(directory).join("api.dll"), bytes).unwrap();
        }
        fs::write(staging.join("api.dll"), b"patch").unwrap();
        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert_eq!(report.applied, 2);
        assert_eq!(
            fs::read(backup.original_dir().join("Binaries/api.dll")).unwrap(),
            b"original one"
        );
        assert_eq!(
            fs::read(backup.original_dir().join("Engine/api.dll")).unwrap(),
            b"original two"
        );
    }

    /// Steam's `installdir` can be a pure wrapper (`common/<name>/<name>/game.exe`).
    /// A crack file with no counterpart must land in the wrapped game root and be
    /// inventoried relative to it, so removal and saved-crack reapply keep working.
    #[test]
    fn counterpart_free_flat_file_lands_in_the_wrapped_game_root() {
        let (_temp, backup, game, staging) = setup();
        let inner = game.join("How to Fish");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("How to Fish.exe"), b"MZ fake").unwrap();
        fs::write(staging.join("OnlineFix.ini"), b"[fix]").unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.files, vec!["How to Fish/OnlineFix.ini"]);
        assert_eq!(fs::read(inner.join("OnlineFix.ini")).unwrap(), b"[fix]");
        assert!(!game.join("OnlineFix.ini").exists());
        assert_eq!(
            applied_paths(&backup, APP_ID).unwrap(),
            vec!["How to Fish/OnlineFix.ini"]
        );
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        assert!(!inner.join("OnlineFix.ini").exists());
        // Removing the applied file must never touch the game itself.
        assert!(inner.join("How to Fish.exe").exists());
        assert!(game.exists());
    }

    #[test]
    fn corrupt_or_unsafe_recovery_state_never_authorizes_deletion() {
        let (temp, backup, game, _staging) = setup();
        let sentinel = temp.path().join("outside-sentinel.txt");
        fs::write(&sentinel, b"outside protected").unwrap();
        fs::write(backup.crack_recovery_path(APP_ID), b"not JSON").unwrap();
        assert!(remove_applied_crack_files(APP_ID, &game, &backup).is_err());
        let mut state = RecoveryInventory {
            version: 1,
            files: BTreeMap::new(),
        };
        state.files.insert(
            "../outside-sentinel.txt".into(),
            RecoveryFile {
                had_original: false,
                original_sha256: None,
                applied_sha256: Some(hash_file(&sentinel).unwrap()),
                pending_sha256: None,
            },
        );
        fs::write(
            backup.crack_recovery_path(APP_ID),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        assert!(remove_applied_crack_files(APP_ID, &game, &backup).is_err());
        assert_eq!(fs::read(sentinel).unwrap(), b"outside protected");
    }

    #[test]
    fn backup_inside_game_is_refused_without_modifying_originals() {
        let (temp, _backup, game, staging) = setup();
        let root = game.join("backup");
        fs::create_dir_all(root.join("original")).unwrap();
        fs::create_dir_all(root.join("crack")).unwrap();
        let backup = GameBackup::for_tests(root);
        fs::write(game.join("api.dll"), b"original sentinel").unwrap();
        fs::write(staging.join("api.dll"), b"patch").unwrap();
        assert!(apply_staged_files(APP_ID, &staging, &game, &backup).is_err());
        assert_eq!(
            fs::read(game.join("api.dll")).unwrap(),
            b"original sentinel"
        );
        assert_eq!(
            fs::read(temp.path().join("protected-sentinel.txt")).unwrap(),
            b"protected"
        );
    }

    #[test]
    fn game_files_named_like_the_recovery_journal_cannot_corrupt_it() {
        let (_temp, backup, game, staging) = setup();
        let name = format!("crack_{APP_ID}.state.json");
        fs::write(game.join(&name), b"legitimate game file").unwrap();
        fs::write(staging.join(&name), b"patch").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        // The journal lives at the backup root; the game file is an ordinary
        // target backed up under original/, so it can never overwrite it.
        assert!(backup.crack_recovery_path(APP_ID).is_file());
        assert_eq!(fs::read(game.join(&name)).unwrap(), b"patch");
        assert_eq!(
            fs::read(backup.original_dir().join(&name)).unwrap(),
            b"legitimate game file"
        );
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        assert_eq!(fs::read(game.join(&name)).unwrap(), b"legitimate game file");
        assert_eq!(
            fs::read(backup.original_dir().join(&name)).unwrap(),
            b"legitimate game file"
        );
    }

    #[cfg(windows)]
    #[test]
    fn recovery_state_save_failure_occurs_before_any_live_change() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("api.dll"), b"pristine sentinel").unwrap();
        fs::write(staging.join("api.dll"), b"patch").unwrap();
        // The recovery state is written before any live file changes; a
        // read-only destination fails that rename while keeping the previous
        // state readable.
        let blocked = backup.crack_recovery_path(APP_ID);
        fs::write(&blocked, br#"{"version":1,"files":{}}"#).unwrap();
        block_replacement(&blocked, true);
        assert!(apply_staged_files(APP_ID, &staging, &game, &backup).is_err());
        assert_eq!(
            fs::read(game.join("api.dll")).unwrap(),
            b"pristine sentinel"
        );
        assert_eq!(
            fs::read(backup.original_dir().join("api.dll")).unwrap(),
            b"pristine sentinel"
        );
        assert!(!backup.crack_dir().join("api.dll").exists());
        block_replacement(&blocked, false);
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert_eq!(
            fs::read(backup.original_dir().join("api.dll")).unwrap(),
            b"pristine sentinel"
        );
    }

    #[cfg(windows)]
    #[test]
    fn case_variant_nested_imports_keep_original_absence_and_one_inventory_path() {
        let (_temp, backup, game, staging) = setup();
        fs::create_dir_all(game.join("Bin")).unwrap();
        fs::create_dir_all(staging.join("Bin")).unwrap();
        fs::write(staging.join("Bin/api.dll"), b"patch one").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::remove_file(staging.join("Bin/api.dll")).unwrap();
        fs::write(staging.join("Bin/API.DLL"), b"patch two").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        reapply_saved_crack_files(APP_ID, &game, &backup).unwrap();
        assert!(!backup.original_dir().join("Bin/api.dll").exists());
        assert_eq!(applied_paths(&backup, APP_ID).unwrap().len(), 1);
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        assert!(!game.join("Bin/api.dll").exists());
    }

    #[test]
    fn rune_wrapper_archive_preserves_new_crack_subdirectories() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("ACMirage.exe"), b"original exe").unwrap();
        fs::write(game.join("upc_r2_loader64.dll"), b"original loader").unwrap();

        fs::write(staging.join("rune.nfo"), b"nfo").unwrap();
        fs::create_dir_all(staging.join("files/RUNE/cache/avatars")).unwrap();
        fs::write(staging.join("files/ACMirage.exe"), b"cracked exe").unwrap();
        fs::write(staging.join("files/upc_r2_loader64.dll"), b"cracked loader").unwrap();
        fs::write(staging.join("files/RUNE/uplay_r264.dll"), b"rune emu").unwrap();
        fs::write(staging.join("files/RUNE/rune.cfg"), b"[Settings]").unwrap();
        fs::write(
            staging.join("files/RUNE/cache/avatars/avatar_64.png"),
            b"png",
        )
        .unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.applied, 6);
        assert_eq!(report.replaced, 2);
        assert_eq!(fs::read(game.join("ACMirage.exe")).unwrap(), b"cracked exe");
        assert_eq!(
            fs::read(game.join("upc_r2_loader64.dll")).unwrap(),
            b"cracked loader"
        );
        assert_eq!(
            fs::read(game.join("RUNE/uplay_r264.dll")).unwrap(),
            b"rune emu"
        );
        assert_eq!(fs::read(game.join("RUNE/rune.cfg")).unwrap(), b"[Settings]");
        assert_eq!(
            fs::read(game.join("RUNE/cache/avatars/avatar_64.png")).unwrap(),
            b"png"
        );
        assert_eq!(fs::read(game.join("rune.nfo")).unwrap(), b"nfo");
        // Flattened stray copies must never appear in the game root.
        assert!(!game.join("uplay_r264.dll").exists());
        assert!(!game.join("rune.cfg").exists());
        assert!(!game.join("avatar_64.png").exists());
        // Saved crack tree mirrors the real game-relative subdirectories.
        assert!(backup.crack_dir().join("RUNE/uplay_r264.dll").is_file());
        assert!(backup
            .crack_dir()
            .join("RUNE/cache/avatars/avatar_64.png")
            .is_file());

        // Removal deletes crack-only files and prunes the empty RUNE tree.
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            6
        );
        assert!(!game.join("RUNE").exists());

        // Saved reapply puts everything back in the right subdirectories.
        reapply_saved_crack_files(APP_ID, &game, &backup).unwrap();
        assert_eq!(
            fs::read(game.join("RUNE/uplay_r264.dll")).unwrap(),
            b"rune emu"
        );
    }

    #[test]
    fn nested_wrapper_and_existing_subdir_preserve_new_crack_subfolders() {
        let (_temp, backup, game, staging) = setup();
        fs::create_dir_all(game.join("Binaries/Win64")).unwrap();
        fs::write(
            game.join("Binaries/Win64/steam_api64.dll"),
            b"original steam",
        )
        .unwrap();

        fs::create_dir_all(staging.join("Release/Crack/Binaries/Win64/steam_settings")).unwrap();
        fs::write(
            staging.join("Release/Crack/Binaries/Win64/steam_api64.dll"),
            b"goldberg steam",
        )
        .unwrap();
        fs::write(
            staging.join("Release/Crack/Binaries/Win64/steam_settings/configs.user.ini"),
            b"[user]",
        )
        .unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.applied, 2);
        assert_eq!(
            fs::read(game.join("Binaries/Win64/steam_api64.dll")).unwrap(),
            b"goldberg steam"
        );
        assert_eq!(
            fs::read(game.join("Binaries/Win64/steam_settings/configs.user.ini")).unwrap(),
            b"[user]"
        );
        assert!(!game.join("configs.user.ini").exists());
    }

    #[test]
    fn purely_additive_hierarchical_crack_preserves_its_subdirectories() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("Game.exe"), b"original exe").unwrap();

        fs::create_dir_all(staging.join("steam_settings")).unwrap();
        fs::write(staging.join("OnlineFix.ini"), b"[fix]").unwrap();
        fs::write(staging.join("steam_settings/configs.user.ini"), b"[user]").unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.applied, 2);
        assert_eq!(fs::read(game.join("OnlineFix.ini")).unwrap(), b"[fix]");
        assert_eq!(
            fs::read(game.join("steam_settings/configs.user.ini")).unwrap(),
            b"[user]"
        );
        assert!(!game.join("configs.user.ini").exists());
    }

    #[test]
    fn wrapped_installdir_preserves_new_crack_subdirectories_inside_inner_root() {
        let (_temp, backup, game, staging) = setup();
        let inner = game.join("How to Fish");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("How to Fish.exe"), b"original exe").unwrap();

        fs::create_dir_all(staging.join("files/RUNE")).unwrap();
        fs::write(staging.join("files/How to Fish.exe"), b"cracked exe").unwrap();
        fs::write(staging.join("files/RUNE/uplay_r264.dll"), b"rune emu").unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.applied, 2);
        assert_eq!(
            fs::read(inner.join("How to Fish.exe")).unwrap(),
            b"cracked exe"
        );
        assert_eq!(
            fs::read(inner.join("RUNE/uplay_r264.dll")).unwrap(),
            b"rune emu"
        );
        assert!(!game.join("uplay_r264.dll").exists());
    }

    #[test]
    fn anchored_file_wins_over_colliding_outer_stray_file() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("Game.exe"), b"original exe").unwrap();

        fs::create_dir_all(staging.join("files")).unwrap();
        fs::write(staging.join("files/Game.exe"), b"cracked exe").unwrap();
        fs::write(staging.join("files/readme.txt"), b"inner readme").unwrap();
        fs::write(staging.join("readme.txt"), b"outer readme").unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.applied, 2);
        assert_eq!(
            fs::read(game.join("readme.txt")).unwrap(),
            b"inner readme",
            "the file inside the anchored crack root must win over a colliding outer file"
        );
    }

    #[test]
    fn removing_applied_crack_restores_originals_so_subsequent_apply_still_anchors() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("ACMirage.exe"), b"original exe").unwrap();

        fs::create_dir_all(staging.join("files/RUNE")).unwrap();
        fs::write(staging.join("files/ACMirage.exe"), b"cracked exe v1").unwrap();
        fs::write(staging.join("files/RUNE/uplay_r264.dll"), b"rune v1").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            2
        );
        assert_eq!(
            fs::read(game.join("ACMirage.exe")).unwrap(),
            b"original exe",
            "replaced original must be restored rather than deleted"
        );
        assert!(!game.join("RUNE").exists());

        // Applying a second hierarchical crack still sees ACMirage.exe on disk,
        // so `files/` anchors and `RUNE/` is preserved.
        fs::write(staging.join("files/ACMirage.exe"), b"cracked exe v2").unwrap();
        fs::write(staging.join("files/RUNE/uplay_r264.dll"), b"rune v2").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(
            fs::read(game.join("ACMirage.exe")).unwrap(),
            b"cracked exe v2"
        );
        assert_eq!(
            fs::read(game.join("RUNE/uplay_r264.dll")).unwrap(),
            b"rune v2"
        );
        assert!(!game.join("uplay_r264.dll").exists());
        assert_eq!(
            fs::read(backup.original_dir().join("ACMirage.exe")).unwrap(),
            b"original exe"
        );
    }

    #[test]
    fn removing_applied_crack_heals_missing_replaced_file_from_original_backup() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("ACMirage.exe"), b"original exe").unwrap();
        fs::write(staging.join("ACMirage.exe"), b"cracked exe").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        // Simulate the cracked exe being quarantined or removed externally.
        fs::remove_file(game.join("ACMirage.exe")).unwrap();

        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        assert_eq!(
            fs::read(game.join("ACMirage.exe")).unwrap(),
            b"original exe"
        );
    }

    #[test]
    fn gta_iv_wrapper_archive_anchors_into_real_game_subdir_when_installdir_has_redist() {
        let (_temp, backup, game, staging) = setup();
        fs::create_dir_all(game.join("GTAIV")).unwrap();
        fs::create_dir_all(game.join("Redistributables")).unwrap();
        fs::write(game.join("GTAIV/GTAIV.exe"), b"original exe").unwrap();
        fs::write(game.join("GTAIV/PlayGTAIV.exe"), b"launcher").unwrap();
        fs::write(game.join("GTAIV/binkw32.dll"), b"bink").unwrap();
        fs::write(game.join("Redistributables/vc_redist.exe"), b"redist").unwrap();
        fs::write(game.join("installscript_sdk.vdf"), b"vdf").unwrap();

        fs::create_dir_all(staging.join("files")).unwrap();
        fs::write(staging.join("files/GTAIV.exe"), b"cracked exe").unwrap();
        fs::write(staging.join("files/1911.dll"), b"1911 dll").unwrap();
        fs::write(staging.join("rzr-grandtheftauto4v12059.nfo"), b"nfo").unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.applied, 3);
        assert_eq!(report.replaced, 1);
        assert_eq!(
            fs::read(game.join("GTAIV/GTAIV.exe")).unwrap(),
            b"cracked exe"
        );
        assert_eq!(fs::read(game.join("GTAIV/1911.dll")).unwrap(), b"1911 dll");
        assert_eq!(
            fs::read(backup.original_dir().join("GTAIV/GTAIV.exe")).unwrap(),
            b"original exe"
        );
        assert!(!game.join("GTAIV.exe").exists());
        assert!(!game.join("1911.dll").exists());

        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            3
        );
        assert_eq!(
            fs::read(game.join("GTAIV/GTAIV.exe")).unwrap(),
            b"original exe"
        );
        assert!(!game.join("GTAIV/1911.dll").exists());
    }

    #[test]
    fn nested_game_subdir_anchor_also_preserves_new_crack_subdirectories() {
        let (_temp, backup, game, staging) = setup();
        fs::create_dir_all(game.join("Engine/Binaries/Win64")).unwrap();
        fs::create_dir_all(game.join("Redist")).unwrap();
        fs::write(
            game.join("Engine/Binaries/Win64/Game-Win64-Shipping.exe"),
            b"original exe",
        )
        .unwrap();
        fs::write(game.join("Redist/dxsetup.exe"), b"redist").unwrap();

        fs::create_dir_all(staging.join("Crack/steam_settings")).unwrap();
        fs::write(
            staging.join("Crack/Game-Win64-Shipping.exe"),
            b"cracked exe",
        )
        .unwrap();
        fs::write(staging.join("Crack/OnlineFix64.dll"), b"fix dll").unwrap();
        fs::write(
            staging.join("Crack/steam_settings/configs.user.ini"),
            b"[user]",
        )
        .unwrap();

        let report = apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert_eq!(report.applied, 3);
        assert_eq!(report.replaced, 1);
        assert_eq!(
            fs::read(game.join("Engine/Binaries/Win64/Game-Win64-Shipping.exe")).unwrap(),
            b"cracked exe"
        );
        assert_eq!(
            fs::read(game.join("Engine/Binaries/Win64/OnlineFix64.dll")).unwrap(),
            b"fix dll"
        );
        assert_eq!(
            fs::read(game.join("Engine/Binaries/Win64/steam_settings/configs.user.ini")).unwrap(),
            b"[user]"
        );
        assert!(!game.join("Game-Win64-Shipping.exe").exists());
        assert!(!game.join("OnlineFix64.dll").exists());
    }

    #[test]
    fn remove_deletes_runtime_modified_crack_only_files_while_keeping_strict_original_guard() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("steam_api64.dll"), b"orig-steam").unwrap();
        fs::write(staging.join("steam_api64.dll"), b"cracked-steam").unwrap();
        fs::write(staging.join("OnlineFix.ini"), b"[Main]\nLanguage=english\n").unwrap();
        fs::write(
            staging.join("steam_emu.ini"),
            b"[Settings]\nUserName=Default\n",
        )
        .unwrap();

        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        // Simulate the game/crack rewriting its own config files on launch.
        fs::write(
            game.join("OnlineFix.ini"),
            b"[Main]\nLanguage=italian\nPlayerName=Rag\n",
        )
        .unwrap();
        fs::write(game.join("steam_emu.ini"), b"[Settings]\nUserName=Player\n").unwrap();

        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            3
        );
        assert_eq!(
            fs::read(game.join("steam_api64.dll")).unwrap(),
            b"orig-steam"
        );
        assert!(!game.join("OnlineFix.ini").exists());
        assert!(!game.join("steam_emu.ini").exists());
        assert!(applied_paths(&backup, APP_ID).unwrap().is_empty());
    }

    #[test]
    fn remove_deletes_cracked_file_and_reports_missing_original_backup() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("steam_api64.dll"), b"orig-steam").unwrap();
        fs::write(staging.join("steam_api64.dll"), b"cracked-steam").unwrap();

        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        // Simulate backup/<appId>/original/steam_api64.dll being deleted.
        fs::remove_file(backup.original_dir().join("steam_api64.dll")).unwrap();

        let mut outcome = CrackRemovalOutcome::default();
        remove_applied_crack_files_into(
            APP_ID,
            &game,
            &backup,
            CrackCleanupPolicy::Strict,
            &mut outcome,
        )
        .unwrap();

        assert!(!game.join("steam_api64.dll").exists());
        assert_eq!(outcome.deleted, vec![game.join("steam_api64.dll")]);
        assert_eq!(
            outcome.missing_original_backups,
            vec![game.join("steam_api64.dll")]
        );
        assert!(applied_paths(&backup, APP_ID).unwrap().is_empty());
        assert!(!load_recovery(&backup, APP_ID)
            .unwrap()
            .files
            .contains_key("steam_api64.dll"));
    }
}
