// Applying crack files with immutable originals and recoverable per-file commits.
// A private sidecar records original absence and applied/pending hashes across
// all sources.

use crate::core::backup::GameBackup;
use crate::crack::locate;
use crate::online::foreign;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::hashing::{hash_file, optional_hash};
use super::io::{atomic_copy, collect_files, remove_empty_parents};
use super::paths::{check_backup_scope, game_relative_path, normalized_relative};
use super::recovery::{
    has_poisoned_original, known_content, load_recovery, save_recovery, verify_original,
    RecoveryFile, RecoveryInventory,
};

/// Well-known emulator/crack configuration files that clean Steam installs
/// never ship. Combined with `online::foreign` markers so crack-only files are
/// never backed up as originals even when already present on disk.
const KNOWN_CRACK_ONLY_CONFIGS: &[&str] = &[
    "steam_emu.ini",
    "flt.ini",
    "codex.ini",
    "rune.ini",
    "tenoke.ini",
    "cream_api.ini",
    "smartsteamemu.ini",
    "ali213.ini",
    "skidrow.ini",
    "3dmgame.ini",
];

/// Precompute which game-relative paths in `relatives` are known crack-only
/// files using a read-only snapshot of both `relatives` and the live game
/// directory. Computing this up front avoids ordering bugs where deleting
/// sibling OFME markers earlier in a loop would change how `winmm.dll` or
/// `*.of` wrappers are classified.
fn classify_crack_only_relatives<'a, I>(game_root: &Path, relatives: I) -> HashSet<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let items: Vec<&str> = relatives.into_iter().collect();
    let mut dir_names: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let mut batch_has_ofme = false;

    for &rel in &items {
        let target = game_root.join(rel);
        let Some(parent) = target.parent().map(Path::to_path_buf) else {
            continue;
        };
        let entry = dir_names.entry(parent.clone()).or_insert_with(|| {
            let mut names = HashSet::new();
            if let Ok(read_dir) = fs::read_dir(&parent) {
                for dir_entry in read_dir.flatten() {
                    if dir_entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        if let Some(name) = dir_entry.file_name().to_str() {
                            names.insert(name.to_ascii_lowercase());
                        }
                    }
                }
            }
            names
        });
        if let Some(name) = target.file_name().and_then(|n| n.to_str()) {
            let lower = name.to_ascii_lowercase();
            if foreign::is_foreign_crack_only_name(&lower) {
                batch_has_ofme = true;
            }
            entry.insert(lower);
        }
    }

    if !batch_has_ofme {
        batch_has_ofme = dir_names
            .values()
            .any(|names| names.iter().any(|n| foreign::is_foreign_crack_only_name(n)));
    }

    let mut crack_only = HashSet::new();
    for &rel in &items {
        let target = game_root.join(rel);
        let Some(lower) = target
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase())
        else {
            continue;
        };
        if foreign::is_foreign_crack_only_name(&lower)
            || KNOWN_CRACK_ONLY_CONFIGS.iter().any(|n| *n == lower)
        {
            crack_only.insert(rel.to_string());
            continue;
        }
        let parent_names = target.parent().and_then(|p| dir_names.get(p));
        if foreign::is_winmm_proxy_name(&lower)
            && parent_names
                .is_some_and(|names| names.iter().any(|n| foreign::is_foreign_crack_only_name(n)))
        {
            crack_only.insert(rel.to_string());
            continue;
        }
        if let Some(stem) = lower.strip_suffix(".of") {
            if !stem.is_empty()
                && (foreign::is_known_of_wrapper_stem_name(stem)
                    || (batch_has_ofme
                        && parent_names
                            .is_some_and(|names| names.contains(&format!("{stem}.dll")))))
            {
                crack_only.insert(rel.to_string());
            }
        }
    }
    crack_only
}

fn remove_poisoned_original_backup(app_id: u32, backup: &GameBackup, relative: &str, reason: &str) {
    let original = backup.original_dir().join(relative);
    if !original.exists() {
        return;
    }
    match fs::remove_file(&original) {
        Ok(()) => {
            remove_empty_parents(&original, &backup.original_dir());
            crate::desk_log_warn!(
                "crack",
                "AppID {}: removed poisoned original backup {} ({})",
                app_id,
                original.display(),
                reason
            );
        }
        Err(err) => {
            crate::desk_log_warn!(
                "crack",
                "AppID {}: failed to remove poisoned original backup {} ({}): {}",
                app_id,
                original.display(),
                reason,
                err
            );
        }
    }
}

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

    let batch_relatives: Vec<String> = planned
        .iter()
        .map(|(_, _, rel)| rel.clone())
        .chain(inventory.files.keys().cloned())
        .collect();
    let crack_only =
        classify_crack_only_relatives(game_root, batch_relatives.iter().map(String::as_str));
    if !crack_only.is_empty() {
        crate::desk_log_info!(
            "crack",
            "AppID {}: pre-classified {} known crack-only path(s) before apply",
            app_id,
            crack_only.len()
        );
    }

    for (source, target, relative) in planned {
        let is_crack_only = crack_only.contains(&relative);
        apply_one(
            app_id,
            source,
            &target,
            &relative,
            is_crack_only,
            backup,
            &mut inventory,
            &mut report,
        )?;
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn apply_one(
    app_id: u32,
    source: &Path,
    target: &Path,
    relative: &str,
    is_crack_only: bool,
    backup: &GameBackup,
    inventory: &mut RecoveryInventory,
    report: &mut ApplyReport,
) -> Result<(), String> {
    let relative = normalized_relative(relative)?;
    let incoming = hash_file(source)?;
    let current = optional_hash(target)?;
    let original = backup.original_dir().join(&relative);
    if !inventory.files.contains_key(&relative) {
        let (original_sha256, unbacked_original) = if is_crack_only {
            remove_poisoned_original_backup(
                app_id,
                backup,
                &relative,
                "known crack-only file cannot be an original",
            );
            if current.is_some() {
                crate::desk_log_info!(
                    "crack",
                    "AppID {}: pre-existing crack-only file {} will not be backed up as original",
                    app_id,
                    relative
                );
            }
            (None, false)
        } else {
            match optional_hash(&original)? {
                Some(hash) if hash == incoming => {
                    remove_poisoned_original_backup(
                        app_id,
                        backup,
                        &relative,
                        "existing original backup matched incoming crack bytes",
                    );
                    (None, true)
                }
                Some(hash) => (Some(hash), false),
                None => match &current {
                    Some(hash) if hash == &incoming => {
                        crate::desk_log_warn!(
                            "crack",
                            "AppID {}: target {} already matches incoming crack bytes with no prior original backup; marking unbacked_original",
                            app_id,
                            relative
                        );
                        (None, true)
                    }
                    Some(hash) => {
                        atomic_copy(target, &original, hash, false)?;
                        (Some(hash.clone()), false)
                    }
                    None => (None, false),
                },
            }
        };
        inventory.files.insert(
            relative.clone(),
            RecoveryFile {
                had_original: original_sha256.is_some(),
                original_sha256,
                applied_sha256: None,
                pending_sha256: None,
                unbacked_original,
            },
        );
    } else if let Some(record) = inventory.files.get_mut(&relative) {
        let poisoned = is_crack_only && record.had_original
            || record.original_sha256.as_deref() == Some(incoming.as_str())
            || has_poisoned_original(record);
        if poisoned {
            remove_poisoned_original_backup(
                app_id,
                backup,
                &relative,
                "healed poisoned original record during re-apply",
            );
            record.had_original = false;
            record.original_sha256 = None;
            record.unbacked_original = !is_crack_only;
            crate::desk_log_warn!(
                "crack",
                "AppID {}: healed poisoned recovery entry for {} during re-apply (crack_only={}, unbacked_original={})",
                app_id,
                relative,
                is_crack_only,
                record.unbacked_original
            );
        }
    }
    let record = inventory.files.get_mut(&relative).expect("record inserted");
    verify_original(&original, record)?;
    if let Some(hash) = &current {
        let allowed = known_content(record, hash) || hash == &incoming || is_crack_only;
        if !allowed {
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
/// Poisoned or known crack-only entries are excluded so heuristic cleanup is
/// never blocked from removing leftover crack files.
pub(crate) fn verified_original_paths_on_disk(
    app_id: u32,
    game_root: &Path,
    backup: &GameBackup,
) -> Result<Vec<PathBuf>, String> {
    if !backup.crack_recovery_path(app_id).is_file() && !backup.has_saved_crack() {
        return Ok(Vec::new());
    }
    let inventory = load_recovery(backup, app_id)?;
    let crack_only =
        classify_crack_only_relatives(game_root, inventory.files.keys().map(String::as_str));
    let mut verified = Vec::new();
    for (relative, record) in &inventory.files {
        if record.unbacked_original
            || has_poisoned_original(record)
            || crack_only.contains(relative)
        {
            continue;
        }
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

enum RemovalAction {
    AlreadyOriginal,
    RestoreOriginal {
        original_hash: String,
    },
    HealMissingOriginal {
        original_hash: String,
    },
    DeleteCrackOnly {
        runtime_modified: bool,
        remove_poisoned_original: bool,
    },
    DeleteWithoutOriginal {
        remove_poisoned_original: bool,
        reason: String,
    },
    MissingWithoutOriginal {
        remove_poisoned_original: bool,
        reason: String,
    },
    ClearAbsentCrackOnly {
        remove_poisoned_original: bool,
    },
    SkipUnrecognized {
        reason: String,
    },
}

fn plan_file_removal(
    target: &Path,
    original: &Path,
    record: &RecoveryFile,
    is_crack_only: bool,
    policy: CrackCleanupPolicy,
) -> Result<RemovalAction, String> {
    let poisoned_original = has_poisoned_original(record);
    let has_unbacked = record.unbacked_original || poisoned_original;
    let original_backup_error = if is_crack_only || has_unbacked {
        None
    } else {
        verify_original(original, record).err()
    };

    match optional_hash(target)? {
        Some(current) => {
            if is_crack_only {
                let matches_applied = record.applied_sha256.as_ref() == Some(&current)
                    || record.pending_sha256.as_ref() == Some(&current);
                return Ok(RemovalAction::DeleteCrackOnly {
                    runtime_modified: !matches_applied,
                    remove_poisoned_original: record.had_original,
                });
            }
            if !has_unbacked && record.original_sha256.as_ref() == Some(&current) {
                // Already matches the verified original (a pending commit
                // failed before touching the live file, or an earlier restore
                // completed before saving the cleared inventory).
                return Ok(RemovalAction::AlreadyOriginal);
            }
            if record.applied_sha256.as_ref() == Some(&current)
                || record.pending_sha256.as_ref() == Some(&current)
            {
                if has_unbacked {
                    let reason = if poisoned_original {
                        "Original backup matched crack bytes; no clean original available"
                            .to_string()
                    } else {
                        "No clean original backup was recorded before crack apply".to_string()
                    };
                    if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                        return Ok(RemovalAction::SkipUnrecognized { reason });
                    }
                    return Ok(RemovalAction::DeleteWithoutOriginal {
                        remove_poisoned_original: poisoned_original,
                        reason,
                    });
                }
                if let Some(original_hash) = record.original_sha256.as_deref() {
                    if let Some(err) = original_backup_error {
                        if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                            return Ok(RemovalAction::SkipUnrecognized { reason: err });
                        }
                        return Ok(RemovalAction::DeleteWithoutOriginal {
                            remove_poisoned_original: false,
                            reason: err,
                        });
                    }
                    return Ok(RemovalAction::RestoreOriginal {
                        original_hash: original_hash.to_string(),
                    });
                }
                return Ok(RemovalAction::DeleteCrackOnly {
                    runtime_modified: false,
                    remove_poisoned_original: false,
                });
            }
            if !record.had_original && !record.unbacked_original {
                // Crack-only files never belonged to the original game, and
                // cracks/emulators routinely rewrite their own config files
                // (e.g. `OnlineFix.ini`, `steam_emu.ini`) at runtime; deleting
                // them is safe regardless of cleanup policy.
                return Ok(RemovalAction::DeleteCrackOnly {
                    runtime_modified: true,
                    remove_poisoned_original: false,
                });
            }
            let reason = format!(
                "Crack target {} has unrecognized bytes; recovery retained",
                target.display()
            );
            if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                return Ok(RemovalAction::SkipUnrecognized { reason });
            }
            Err(reason)
        }
        None => {
            if is_crack_only {
                return Ok(RemovalAction::ClearAbsentCrackOnly {
                    remove_poisoned_original: record.had_original,
                });
            }
            if has_unbacked {
                let reason = if poisoned_original {
                    "Original backup matched crack bytes; cannot heal missing file".to_string()
                } else {
                    "No clean original backup available to heal missing file".to_string()
                };
                if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                    return Ok(RemovalAction::SkipUnrecognized { reason });
                }
                return Ok(RemovalAction::MissingWithoutOriginal {
                    remove_poisoned_original: poisoned_original,
                    reason,
                });
            }
            if let Some(original_hash) = record.original_sha256.as_deref() {
                // Heal a missing replaced file from the verified original backup.
                if let Some(err) = original_backup_error {
                    if policy == CrackCleanupPolicy::OnlineConflictCleanup {
                        return Ok(RemovalAction::SkipUnrecognized { reason: err });
                    }
                    return Ok(RemovalAction::MissingWithoutOriginal {
                        remove_poisoned_original: false,
                        reason: err,
                    });
                }
                return Ok(RemovalAction::HealMissingOriginal {
                    original_hash: original_hash.to_string(),
                });
            }
            Ok(RemovalAction::ClearAbsentCrackOnly {
                remove_poisoned_original: false,
            })
        }
    }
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
    let crack_only =
        classify_crack_only_relatives(game_root, inventory.files.keys().map(String::as_str));
    let active: Vec<_> = inventory
        .files
        .iter()
        .filter(|(relative, record)| {
            record.applied_sha256.is_some()
                || record.pending_sha256.is_some()
                || (record.had_original && crack_only.contains(relative.as_str()))
        })
        .map(|(relative, _)| relative.clone())
        .collect();
    crate::desk_log_info!(
        "crack",
        "AppID {}: crack removal preflight evaluating {} tracked path(s) (policy={:?}, pre-classified crack_only={})",
        app_id,
        active.len(),
        policy,
        crack_only.len()
    );

    // Phase 1: read-only preflight plan for every candidate path. Under Strict
    // policy, any unrecognized-bytes refusal aborts here before touching disk
    // or mutating the recovery journal.
    let mut plan: Vec<(String, PathBuf, RemovalAction)> = Vec::with_capacity(active.len());
    for relative in active {
        let target = game_root.join(&relative);
        let _ = game_relative_path(&target, game_root)?;
        let record = inventory.files.get(&relative).expect("active record");
        let original = backup.original_dir().join(&relative);
        let is_crack_only = crack_only.contains(&relative);
        let action = match plan_file_removal(&target, &original, record, is_crack_only, policy) {
            Ok(action) => action,
            Err(reason) => {
                crate::desk_log_warn!(
                    "crack",
                    "AppID {}: strict crack removal preflight refused on {} ({}); no files or recovery entries were modified",
                    app_id,
                    relative,
                    reason
                );
                return Err(reason);
            }
        };
        plan.push((relative, target, action));
    }

    // Phase 2: execute planned mutations, persisting the recovery journal after
    // each file so an unexpected mid-run I/O failure preserves exact progress.
    for (relative, target, action) in plan {
        let original = backup.original_dir().join(&relative);
        let mut drop_from_inventory = false;
        match action {
            RemovalAction::AlreadyOriginal => {
                outcome.already_original.push(target);
            }
            RemovalAction::RestoreOriginal { original_hash } => {
                atomic_copy(&original, &target, &original_hash, true)?;
                crate::desk_log_info!(
                    "crack",
                    "AppID {}: restored original game file {}",
                    app_id,
                    target.display()
                );
                outcome.restored.push(target);
            }
            RemovalAction::HealMissingOriginal { original_hash } => {
                atomic_copy(&original, &target, &original_hash, true)?;
                crate::desk_log_info!(
                    "crack",
                    "AppID {}: healed missing original game file from backup {}",
                    app_id,
                    target.display()
                );
                outcome.restored.push(target);
            }
            RemovalAction::DeleteCrackOnly {
                runtime_modified,
                remove_poisoned_original,
            } => {
                fs::remove_file(&target)
                    .map_err(|e| format!("Remove {}: {e}", target.display()))?;
                remove_empty_parents(&target, game_root);
                if remove_poisoned_original {
                    remove_poisoned_original_backup(
                        app_id,
                        backup,
                        &relative,
                        "known crack-only file had poisoned original backup",
                    );
                    drop_from_inventory = true;
                    crate::desk_log_warn!(
                        "crack",
                        "AppID {}: deleted known crack-only file {} with poisoned original record (runtime_modified={})",
                        app_id,
                        target.display(),
                        runtime_modified
                    );
                } else if runtime_modified {
                    crate::desk_log_info!(
                        "crack",
                        "AppID {}: deleted runtime-modified crack-only file {}",
                        app_id,
                        target.display()
                    );
                } else {
                    crate::desk_log_info!(
                        "crack",
                        "AppID {}: deleted crack-only file {}",
                        app_id,
                        target.display()
                    );
                }
                outcome.deleted.push(target);
            }
            RemovalAction::DeleteWithoutOriginal {
                remove_poisoned_original,
                reason,
            } => {
                fs::remove_file(&target)
                    .map_err(|e| format!("Remove {}: {e}", target.display()))?;
                remove_empty_parents(&target, game_root);
                if remove_poisoned_original {
                    remove_poisoned_original_backup(
                        app_id,
                        backup,
                        &relative,
                        "original backup matched applied crack bytes",
                    );
                }
                crate::desk_log_warn!(
                    "crack",
                    "AppID {}: deleted cracked file {} without restoring original ({})",
                    app_id,
                    target.display(),
                    reason
                );
                outcome.deleted.push(target.clone());
                outcome.missing_original_backups.push(target);
                drop_from_inventory = true;
            }
            RemovalAction::MissingWithoutOriginal {
                remove_poisoned_original,
                reason,
            } => {
                if remove_poisoned_original {
                    remove_poisoned_original_backup(
                        app_id,
                        backup,
                        &relative,
                        "original backup matched crack bytes for missing file",
                    );
                }
                crate::desk_log_warn!(
                    "crack",
                    "AppID {}: cannot heal missing original game file {} ({})",
                    app_id,
                    target.display(),
                    reason
                );
                outcome.missing_original_backups.push(target);
                drop_from_inventory = true;
            }
            RemovalAction::ClearAbsentCrackOnly {
                remove_poisoned_original,
            } => {
                if remove_poisoned_original {
                    remove_poisoned_original_backup(
                        app_id,
                        backup,
                        &relative,
                        "known crack-only file already absent on disk",
                    );
                    drop_from_inventory = true;
                }
            }
            RemovalAction::SkipUnrecognized { reason } => {
                outcome
                    .skipped_unrecognized
                    .push((relative, target, reason));
                continue;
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
    fn repeated_import_keeps_the_first_original_without_saving_crack_bytes() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("api.dll"), b"pristine").unwrap();
        fs::write(staging.join("api.dll"), b"patch one").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::write(staging.join("api.dll"), b"patch two").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert_eq!(
            fs::read(backup.original_dir().join("api.dll")).unwrap(),
            b"pristine"
        );
        assert_eq!(fs::read(game.join("api.dll")).unwrap(), b"patch two");
        assert!(!backup.crack_dir().join("api.dll").exists());
        assert!(!backup.has_saved_crack());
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
    fn originally_absent_file_never_becomes_an_original_on_reimport() {
        let (_temp, backup, game, staging) = setup();
        fs::write(staging.join("added.dll"), b"patch one").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        fs::write(staging.join("added.dll"), b"patch two").unwrap();
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert!(!backup.original_dir().join("added.dll").exists());
        assert!(load_recovery(&backup, APP_ID).unwrap().files["added.dll"]
            .original_sha256
            .is_none());
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            1
        );
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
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

    #[cfg(windows)]
    #[test]
    fn failed_target_copy_keeps_original_live_and_pending_removal_does_not_delete_it() {
        let (_temp, backup, game, staging) = setup();
        let source = staging.join("api.dll");
        let target = game.join("api.dll");
        fs::write(&target, b"pristine sentinel").unwrap();
        fs::write(&source, b"patch").unwrap();
        // A real rename failure while keeping the target readable for hashing.
        block_replacement(&target, true);
        assert!(apply_staged_files(APP_ID, &staging, &game, &backup).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"pristine sentinel");
        assert!(load_recovery(&backup, APP_ID).unwrap().files["api.dll"]
            .pending_sha256
            .is_some());
        block_replacement(&target, false);
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            0
        );
        assert_eq!(fs::read(&target).unwrap(), b"pristine sentinel");
        assert_eq!(
            fs::read(backup.original_dir().join("api.dll")).unwrap(),
            b"pristine sentinel"
        );
        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"patch");
        assert!(!backup.crack_dir().join("api.dll").exists());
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
                unbacked_original: false,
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
        // Crack bytes are never duplicated into backup/crack/.
        assert!(!backup.has_saved_crack());

        // Removal deletes crack-only files and prunes the empty RUNE tree.
        assert_eq!(
            remove_applied_crack_files(APP_ID, &game, &backup).unwrap(),
            6
        );
        assert!(!game.join("RUNE").exists());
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

    #[test]
    fn apply_over_existing_ofme_crack_never_backs_up_crack_files_as_originals() {
        let (_temp, backup, game, staging) = setup();
        fs::create_dir_all(game.join("Game_Data/Plugins/x86_64")).unwrap();
        // Pre-existing untracked OFME crack on disk (with runtime-edited OnlineFix.ini).
        fs::write(
            game.join("OnlineFix.ini"),
            b"[Main]\nRealAppId=1478500\n[Hashes]\n1337=abc\n",
        )
        .unwrap();
        fs::write(game.join("OnlineFix64.dll"), b"ofme-dll").unwrap();
        fs::write(game.join("winmm.dll"), b"ofme-winmm").unwrap();
        fs::write(
            game.join("Game_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of"),
            b"ofme-eos-wrapper",
        )
        .unwrap();
        fs::write(
            game.join("Game_Data/Plugins/x86_64/steam_api64.dll"),
            b"ofme-steam-api",
        )
        .unwrap();

        // Incoming crack archive has the same OFME files (fresh OnlineFix.ini template).
        fs::create_dir_all(staging.join("Game_Data/Plugins/x86_64")).unwrap();
        fs::write(
            staging.join("OnlineFix.ini"),
            b"[Main]\nRealAppId=1478500\n",
        )
        .unwrap();
        fs::write(staging.join("OnlineFix64.dll"), b"ofme-dll").unwrap();
        fs::write(staging.join("winmm.dll"), b"ofme-winmm").unwrap();
        fs::write(
            staging.join("Game_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of"),
            b"ofme-eos-wrapper",
        )
        .unwrap();
        fs::write(
            staging.join("Game_Data/Plugins/x86_64/steam_api64.dll"),
            b"ofme-steam-api",
        )
        .unwrap();

        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        for rel in [
            "OnlineFix.ini",
            "OnlineFix64.dll",
            "winmm.dll",
            "Game_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of",
            "Game_Data/Plugins/x86_64/steam_api64.dll",
        ] {
            assert!(
                !backup.original_dir().join(rel).exists(),
                "crack file {rel} must not be copied into original backup"
            );
        }

        let state = load_recovery(&backup, APP_ID).unwrap();
        for crack_only in [
            "OnlineFix.ini",
            "OnlineFix64.dll",
            "winmm.dll",
            "Game_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of",
        ] {
            let rec = &state.files[crack_only];
            assert!(!rec.had_original, "{crack_only} must not have had_original");
            assert!(rec.original_sha256.is_none());
            assert!(!rec.unbacked_original);
        }

        let steam_api = &state.files["Game_Data/Plugins/x86_64/steam_api64.dll"];
        assert!(!steam_api.had_original);
        assert!(steam_api.original_sha256.is_none());
        assert!(steam_api.unbacked_original);
    }

    #[test]
    fn reapply_heals_previously_poisoned_original_record() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("OnlineFix.ini"), b"[Main]\nEdited=1\n").unwrap();
        fs::write(game.join("steam_api64.dll"), b"cracked-steam").unwrap();
        fs::write(staging.join("OnlineFix.ini"), b"[Main]\n").unwrap();
        fs::write(staging.join("steam_api64.dll"), b"cracked-steam").unwrap();

        let ini_hash = hash_file(&staging.join("OnlineFix.ini")).unwrap();
        let dll_hash = hash_file(&staging.join("steam_api64.dll")).unwrap();
        fs::write(backup.original_dir().join("OnlineFix.ini"), b"[Main]\n").unwrap();
        fs::write(
            backup.original_dir().join("steam_api64.dll"),
            b"cracked-steam",
        )
        .unwrap();

        let mut files = std::collections::BTreeMap::new();
        files.insert(
            "OnlineFix.ini".to_string(),
            RecoveryFile {
                had_original: true,
                original_sha256: Some(ini_hash.clone()),
                applied_sha256: Some(ini_hash),
                pending_sha256: None,
                unbacked_original: false,
            },
        );
        files.insert(
            "steam_api64.dll".to_string(),
            RecoveryFile {
                had_original: true,
                original_sha256: Some(dll_hash.clone()),
                applied_sha256: Some(dll_hash),
                pending_sha256: None,
                unbacked_original: false,
            },
        );
        save_recovery(&backup, APP_ID, &RecoveryInventory { version: 1, files }).unwrap();

        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();

        assert!(!backup.original_dir().join("OnlineFix.ini").exists());
        assert!(!backup.original_dir().join("steam_api64.dll").exists());
        let state = load_recovery(&backup, APP_ID).unwrap();
        assert!(!state.files["OnlineFix.ini"].had_original);
        assert!(!state.files["OnlineFix.ini"].unbacked_original);
        assert!(!state.files["steam_api64.dll"].had_original);
        assert!(state.files["steam_api64.dll"].unbacked_original);
    }

    #[test]
    fn remove_deletes_unbacked_original_and_reports_verify_warning() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("steam_api64.dll"), b"cracked-steam").unwrap();
        fs::write(game.join("OnlineFix.ini"), b"[Main]\n").unwrap();
        fs::write(game.join("OnlineFix64.dll"), b"ofme-dll").unwrap();

        fs::write(staging.join("steam_api64.dll"), b"cracked-steam").unwrap();
        fs::write(staging.join("OnlineFix.ini"), b"[Main]\n").unwrap();
        fs::write(staging.join("OnlineFix64.dll"), b"ofme-dll").unwrap();

        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        // Simulate runtime rewrite of OnlineFix.ini on launch.
        fs::write(game.join("OnlineFix.ini"), b"[Main]\n[Hashes]\n1337=xyz\n").unwrap();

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
        assert!(!game.join("OnlineFix.ini").exists());
        assert!(!game.join("OnlineFix64.dll").exists());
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

    #[test]
    fn remove_refuses_unbacked_original_when_externally_modified() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("steam_api64.dll"), b"cracked-steam").unwrap();
        fs::write(staging.join("steam_api64.dll"), b"cracked-steam").unwrap();

        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        // Simulate Steam Verify replacing cracked dll with a genuine Steam dll.
        fs::write(game.join("steam_api64.dll"), b"clean-steam-verified").unwrap();

        let err = remove_applied_crack_files(APP_ID, &game, &backup).unwrap_err();
        assert!(err.contains("unrecognized bytes"));
        assert_eq!(
            fs::read(game.join("steam_api64.dll")).unwrap(),
            b"clean-steam-verified"
        );
    }

    #[test]
    fn remove_recovers_from_legacy_poisoned_big_walk_state() {
        let (_temp, backup, game, _staging) = setup();
        fs::create_dir_all(game.join("Big Walk_Data/Plugins/x86_64")).unwrap();
        fs::create_dir_all(backup.original_dir().join("Big Walk_Data/Plugins/x86_64")).unwrap();

        let entries: &[(&str, &[u8], &[u8], bool)] = &[
            (
                "OnlineFix.ini",
                b"[Main]\n[Hashes]\n0=aaa\n",
                b"[Main]\n[Hashes]\n0=aaa\n1337=bbb\n",
                true,
            ),
            (
                "OnlineFix.url",
                b"[InternetShortcut]\n",
                b"[InternetShortcut]\n",
                true,
            ),
            ("OnlineFix64.dll", b"ofme-dll", b"ofme-dll", true),
            ("SteamOverlay64.dll", b"ofme-overlay", b"ofme-overlay", true),
            (
                "dlllist.txt",
                b"OnlineFix64.dll\n",
                b"OnlineFix64.dll\n",
                true,
            ),
            ("winmm.dll", b"ofme-winmm", b"ofme-winmm", true),
            (
                "Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of",
                b"ofme-eos-of",
                b"ofme-eos-of",
                false,
            ),
            (
                "Big Walk_Data/Plugins/x86_64/steam_api64.dll",
                b"cracked-steam",
                b"cracked-steam",
                true,
            ),
        ];

        let mut files = std::collections::BTreeMap::new();
        for &(rel, orig_bytes, live_bytes, active) in entries {
            let orig_path = backup.original_dir().join(rel);
            let live_path = game.join(rel);
            fs::write(&orig_path, orig_bytes).unwrap();
            fs::write(&live_path, live_bytes).unwrap();
            let orig_hash = hash_file(&orig_path).unwrap();
            files.insert(
                rel.to_string(),
                RecoveryFile {
                    had_original: true,
                    original_sha256: Some(orig_hash.clone()),
                    applied_sha256: active.then_some(orig_hash),
                    pending_sha256: None,
                    unbacked_original: false,
                },
            );
        }
        save_recovery(&backup, APP_ID, &RecoveryInventory { version: 1, files }).unwrap();

        // Poisoned and crack-only entries must never be treated as verified originals.
        assert!(verified_original_paths_on_disk(APP_ID, &game, &backup)
            .unwrap()
            .is_empty());

        let mut outcome = CrackRemovalOutcome::default();
        remove_applied_crack_files_into(
            APP_ID,
            &game,
            &backup,
            CrackCleanupPolicy::Strict,
            &mut outcome,
        )
        .unwrap();

        for &(rel, _, _, _) in entries {
            assert!(!game.join(rel).exists(), "{rel} should have been deleted");
            assert!(
                !backup.original_dir().join(rel).exists(),
                "poisoned original backup for {rel} should have been removed"
            );
        }
        assert_eq!(
            outcome.missing_original_backups,
            vec![game.join("Big Walk_Data/Plugins/x86_64/steam_api64.dll")]
        );
        assert!(applied_paths(&backup, APP_ID).unwrap().is_empty());
    }

    #[test]
    fn strict_removal_preflight_refuses_without_mutating_earlier_files_or_inventory() {
        let (_temp, backup, game, staging) = setup();
        fs::write(game.join("a.dll"), b"orig-a").unwrap();
        fs::write(game.join("z.dll"), b"orig-z").unwrap();
        fs::write(staging.join("a.dll"), b"crack-a").unwrap();
        fs::write(staging.join("z.dll"), b"crack-z").unwrap();

        apply_staged_files(APP_ID, &staging, &game, &backup).unwrap();
        // Modify the alphabetically-later file so a non-preflight loop would
        // mutate `a.dll` and clear its recovery entry before failing on `z.dll`.
        fs::write(game.join("z.dll"), b"unknown-external-bytes").unwrap();

        let err = remove_applied_crack_files(APP_ID, &game, &backup).unwrap_err();
        assert!(err.contains("unrecognized bytes"));
        assert_eq!(
            fs::read(game.join("a.dll")).unwrap(),
            b"crack-a",
            "earlier file must remain untouched when strict preflight fails"
        );
        assert_eq!(
            applied_paths(&backup, APP_ID).unwrap(),
            vec!["a.dll".to_string(), "z.dll".to_string()],
            "recovery inventory must remain completely intact when strict preflight fails"
        );
    }
}
