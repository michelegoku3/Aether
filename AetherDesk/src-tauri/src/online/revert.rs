//! Verified, retryable rollback of the UCOnline2 deployment journal.
//!
//! Completed entries are retired only after their filesystem action succeeds.
//! A private restore checkpoint bridges a successful rename and a failed
//! journal save, so a retry never deletes an original already restored.

use super::conflict_cleanup::{cleanup_orphaned_uco2, cleanup_warning};
use crate::core::state_io::write_atomic;
use crate::external_tools::fs::move_path;
use crate::online::deploy::{backup_dir_for, Journal, JournalEntry};
use crate::online::state::OnlineStateStore;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub(super) const RESTORE_CHECKPOINT: &str = "rollback_pending.json";

/// Text shown before the destructive, journal-less cleanup.
const CONFIRM_CLEANUP_MESSAGE: &str =
    "No recovery journal found. AetherDesk can remove the known UCO2 files, but some \
     legitimate game files may also be removed. You can easily restore them by verifying the \
     game file integrity.\n\nContinue?";

/// Result of `disable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisableOutcome {
    /// The journal is gone and the cleanup is destructive: ask the user, then
    /// call again with `confirm_cleanup = true`.
    ConfirmationRequired { message: String },
    /// Files were restored (journal) or removed (confirmed cleanup).
    Done {
        message: String,
        warning: Option<String>,
    },
}

pub fn disable(
    app_id: u32,
    backup_root: &Path,
    state_path: &Path,
    game_root: Option<&Path>,
    confirm_cleanup: bool,
) -> Result<DisableOutcome, String> {
    let backup_dir = backup_dir_for(backup_root, app_id);
    // Do not turn a corrupt/unreadable recovery index into an empty store.
    let mut store: OnlineStateStore = match fs::read_to_string(state_path) {
        Ok(content) => serde_json::from_str(&content).map_err(|e| {
            crate::desk_log_error!(
                "online",
                "Invalid online state {}: {e}",
                state_path.display()
            );
            "Could not read the online state file.".to_string()
        })?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => OnlineStateStore::default(),
        Err(error) => {
            crate::desk_log_error!(
                "online",
                "Read online state {}: {error}",
                state_path.display()
            );
            return Err("Could not read the online state file.".to_string());
        }
    };
    let journal_path = backup_dir.join("journal.json");
    let mut journal: Journal = match fs::read_to_string(&journal_path) {
        Ok(content) => serde_json::from_str(&content).map_err(|e| {
            crate::desk_log_error!(
                "online",
                "Invalid recovery journal {}: {e}",
                journal_path.display()
            );
            "Could not read the online recovery journal.".to_string()
        })?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return handle_missing_journal(
                app_id,
                &backup_dir,
                state_path,
                &mut store,
                game_root,
                confirm_cleanup,
            );
        }
        Err(error) => {
            crate::desk_log_error!(
                "online",
                "Read recovery journal {}: {error}",
                journal_path.display()
            );
            return Err("Could not read the online recovery journal.".to_string());
        }
    };

    revert_from_journal(&mut journal, &backup_dir)?;
    // The now-empty journal stays available if persisting the index fails.
    if store.get(app_id).is_some() {
        store.remove(app_id, state_path)?;
    }
    remove_file_if_present(&journal_path)?;
    remove_empty_dir(&backup_dir)?;
    Ok(DisableOutcome::Done {
        message: "Online disabled: journaled files restored and state cleared.".into(),
        warning: None,
    })
}

/// Journal-less path: either confirm the destructive cleanup or run it.
///
/// When the whole AetherDesk folder was deleted, journal, state and originals
/// are gone together. The only safe action left is removing the known UCO2
/// files, which may also hit legitimate files -> explicit confirmation and a
/// verify-integrity warning afterwards.
fn handle_missing_journal(
    app_id: u32,
    backup_dir: &Path,
    state_path: &Path,
    store: &mut OnlineStateStore,
    game_root: Option<&Path>,
    confirm_cleanup: bool,
) -> Result<DisableOutcome, String> {
    let uco2_present = game_root.is_some_and(|root| crate::online::foreign::scan(root).uco2);
    let backup_has_content = backup_dir.exists() && backup_dir_has_content(backup_dir)?;
    let record_exists = store.get(app_id).is_some();

    if uco2_present {
        if !confirm_cleanup {
            return Ok(DisableOutcome::ConfirmationRequired {
                message: CONFIRM_CLEANUP_MESSAGE.into(),
            });
        }
        let root = game_root.ok_or_else(|| {
            "The game folder could not be found. Cannot remove UCO2 files safely.".to_string()
        })?;
        let removed = cleanup_orphaned_uco2(root)?;
        if record_exists {
            store.remove(app_id, state_path)?;
        }
        // Never delete originals: without the journal they cannot be mapped
        // back, so they stay available for manual recovery.
        let warning = cleanup_warning(
            "UCO2 files were removed.",
            &removed,
            backup_has_content.then_some(backup_dir),
        );
        return Ok(DisableOutcome::Done {
            message: "Online disabled. UCO2 files removed without a recovery journal.".into(),
            warning: Some(warning),
        });
    }

    if backup_has_content {
        crate::desk_log_warn!(
            "online",
            "Recovery journal is missing at {}; backups retained for manual recovery",
            backup_dir.join("journal.json").display()
        );
        return Err(
            "Recovery journal is missing. Existing backups were kept for manual recovery."
                .to_string(),
        );
    }

    if record_exists && game_root.is_none() {
        crate::desk_log_warn!(
            "online",
            "Missing journal for app {} with unknown game_root; preserving state record",
            app_id
        );
        return Err(
            "Recovery journal is missing and the game folder could not be located. State was preserved to avoid leaving UCO2 files behind."
                .to_string(),
        );
    }

    if record_exists {
        store.remove(app_id, state_path)?;
        return Ok(DisableOutcome::Done {
            message: "No tracked UCO2 deployment to restore. Stale state cleared.".into(),
            warning: None,
        });
    }

    // An empty leftover backup dir (e.g. from a failed enable) is not "state":
    // clean it and report the no-op instead of erroring.
    if backup_dir.exists() {
        let _ = fs::remove_dir(backup_dir);
    }
    Ok(DisableOutcome::Done {
        message: "No tracked UCOnline2 deployment to restore; no files changed.".into(),
        warning: None,
    })
}

/// True when the backup dir holds anything worth retaining (originals,
/// journals, checkpoints). An existing-but-empty dir is just litter.
fn backup_dir_has_content(backup_dir: &Path) -> Result<bool, String> {
    match fs::read_dir(backup_dir) {
        Ok(mut entries) => Ok(entries.next().is_some()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "Read backup directory {}: {error}",
            backup_dir.display()
        )),
    }
}

pub(super) fn remove_file_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Remove {}: {error}", path.display())),
    }
}

fn remove_empty_dir(path: &Path) -> Result<(), String> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(format!(
            "Remove empty directory {}: {error}",
            path.display()
        )),
    }
}

/// Reverts the entries a failed deploy recorded in memory, newest first.
///
/// Unlike [`disable`], this does not need the journal on disk: a deploy that
/// fails while saving the journal still has to put back the original it has
/// already moved. The caller owns the cleanup of the journal and backup dir.
pub(crate) fn rollback_partial(journal: &Journal, backup_dir: &Path) -> Result<(), String> {
    for entry in journal.entries.iter().rev() {
        match entry {
            JournalEntry::Deployed { path } => {
                remove_file_if_present(path)?;
                if let Some(parent) = path.parent().filter(|parent| {
                    parent
                        .file_name()
                        .is_some_and(|name| name.eq_ignore_ascii_case("plugins"))
                }) {
                    remove_empty_dir(parent)?;
                }
            }
            JournalEntry::BackedUp { original, backup } => {
                restore_backup(original, backup, backup_dir)?;
            }
        }
    }
    remove_file_if_present(&backup_dir.join(RESTORE_CHECKPOINT))?;
    let originals = backup_dir.join("original");
    match fs::remove_dir(&originals) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Original backups remain at {}; they were not restored: {error}",
                originals.display()
            ))
        }
    }
    Ok(())
}

/// Drops the journal and the now-empty backup directory left by a successful
/// automatic rollback, so a later Disable does not replay empty entries.
pub(crate) fn cleanup_rolled_back_backup(backup_dir: &Path) {
    let _ = remove_file_if_present(&backup_dir.join("journal.json"));
    let _ = remove_empty_dir(backup_dir);
}

fn revert_from_journal(journal: &mut Journal, backup_dir: &Path) -> Result<(), String> {
    while let Some(entry) = journal.entries.last() {
        match entry {
            JournalEntry::Deployed { path } => {
                remove_file_if_present(path)?;
                if let Some(parent) = path.parent().filter(|parent| {
                    parent
                        .file_name()
                        .is_some_and(|name| name.eq_ignore_ascii_case("plugins"))
                }) {
                    // Remove owned empty deployment directories BEFORE restoring originals.
                    remove_empty_dir(parent)?;
                }
            }
            JournalEntry::BackedUp { original, backup } => {
                restore_backup(original, backup, backup_dir)?;
            }
        }
        let _ = journal.entries.pop();
        journal.save(backup_dir)?;
        remove_file_if_present(&backup_dir.join(RESTORE_CHECKPOINT))?;
    }
    remove_file_if_present(&backup_dir.join(RESTORE_CHECKPOINT))?;
    // Never discard originals not accounted for by the journal (e.g. a failed enable).
    let originals = backup_dir.join("original");
    match fs::remove_dir(&originals) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Original backups remain at {}; recovery state retained: {error}",
                originals.display()
            ))
        }
    }
    Ok(())
}

fn restore_backup(original: &Path, backup: &Path, backup_dir: &Path) -> Result<(), String> {
    let checkpoint_path = backup_dir.join(RESTORE_CHECKPOINT);
    if !backup.try_exists().map_err(|e| e.to_string())? {
        // A previous rename may have succeeded just before journal.save failed.
        let content = fs::read_to_string(&checkpoint_path).map_err(|e| {
            format!(
                "Missing backup {}; cannot prove restoration: {e}",
                backup.display()
            )
        })?;
        let (saved_original, saved_backup, expected): (PathBuf, PathBuf, String) =
            serde_json::from_str(&content).map_err(|e| e.to_string())?;
        if saved_original == original
            && saved_backup == backup
            && fingerprint(original)? == expected
        {
            return Ok(());
        }
        return Err(format!(
            "Missing backup {}; restored content not verified",
            backup.display()
        ));
    }
    let expected = fingerprint(backup)?;
    if original.try_exists().map_err(|e| e.to_string())? {
        // A cross-volume move copies first and deletes second: if removal
        // crashed, the original already holds the restored bytes and only the
        // leftover backup must go. Idempotent retry instead of a false collision.
        if fingerprint(original)? == expected {
            remove_backup(backup)?;
            return Ok(());
        }
        // A deployed plugins directory may exist even when a plugin copy failed.
        // Only an EMPTY directory can be removed; never overwrite user collisions.
        let metadata = fs::symlink_metadata(original).map_err(|e| e.to_string())?;
        let linked = crate::util::fs::is_symlink_or_reparse_point(&metadata);
        if !linked && backup.is_dir() && metadata.is_dir() {
            fs::remove_dir(original).map_err(|e| {
                format!(
                    "Restore collision at {}; backup retained: {e}",
                    original.display()
                )
            })?;
        } else {
            return Err(format!(
                "Restore collision at {}; backup retained at {}",
                original.display(),
                backup.display()
            ));
        }
    }
    let checkpoint =
        serde_json::to_vec(&(original, backup, &expected)).map_err(|e| e.to_string())?;
    write_atomic(&checkpoint_path, &checkpoint)?;
    if let Some(parent) = original.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    move_path(backup, original).map_err(|e| {
        format!(
            "Restore {} from {}: {e}",
            original.display(),
            backup.display()
        )
    })?;
    if fingerprint(original)? != expected {
        return Err(format!(
            "Restored content differs at {}; checkpoint retained",
            original.display()
        ));
    }
    Ok(())
}

fn remove_backup(backup: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(backup).map_err(|e| e.to_string())?;
    if metadata.is_dir() {
        fs::remove_dir_all(backup).map_err(|e| format!("Remove backup {}: {e}", backup.display()))
    } else {
        remove_file_if_present(backup)
    }
}

fn fingerprint(path: &Path) -> Result<String, String> {
    fn visit(path: &Path, digest: &mut Sha256) -> Result<(), String> {
        let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        let linked = crate::util::fs::is_symlink_or_reparse_point(&metadata);
        if linked {
            return Err(format!(
                "Cannot fingerprint linked backup {}",
                path.display()
            ));
        }
        if metadata.is_dir() {
            digest.update(b"D");
            let mut entries = fs::read_dir(path)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            entries.sort_by_key(fs::DirEntry::file_name);
            // Encode tree boundaries, not just preorder names and contents.
            let count = u64::try_from(entries.len()).map_err(|e| e.to_string())?;
            digest.update(count.to_le_bytes());
            for entry in entries {
                let name = entry.file_name();
                let bytes = name.as_encoded_bytes();
                let length = u64::try_from(bytes.len()).map_err(|e| e.to_string())?;
                digest.update(length.to_le_bytes());
                digest.update(bytes);
                visit(&entry.path(), digest)?;
            }
        } else if metadata.is_file() {
            digest.update(b"F");
            digest.update(metadata.len().to_le_bytes());
            let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
            let mut buffer = [0_u8; 16 * 1024];
            loop {
                let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
            }
        } else {
            return Err(format!(
                "Cannot fingerprint special file {}",
                path.display()
            ));
        }
        Ok(())
    }
    let mut digest = Sha256::new();
    visit(path, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::online::deploy::backup_dir_for;

    fn empty_ctx() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("uc_online2.json");
        let game_root = temp.path().join("game");
        fs::create_dir_all(&game_root).unwrap();
        (temp, backup_root, state_path, game_root)
    }

    #[test]
    fn disable_without_any_state_is_a_noop_not_an_error() {
        let (_temp, backup_root, state_path, game_root) = empty_ctx();
        let outcome = disable(4242, &backup_root, &state_path, Some(&game_root), false).unwrap();
        let DisableOutcome::Done { message, .. } = outcome else {
            panic!("expected Done");
        };
        assert!(message.contains("No tracked"), "got: {message}");
    }

    #[test]
    fn disable_cleans_an_empty_leftover_backup_dir() {
        let (_temp, backup_root, state_path, game_root) = empty_ctx();
        fs::create_dir_all(backup_dir_for(&backup_root, 4242)).unwrap();
        let outcome = disable(4242, &backup_root, &state_path, Some(&game_root), false).unwrap();
        let DisableOutcome::Done { message, .. } = outcome else {
            panic!("expected Done");
        };
        assert!(message.contains("No tracked"), "got: {message}");
        assert!(!backup_dir_for(&backup_root, 4242).exists());
    }

    #[test]
    fn disable_refuses_orphaned_backups_without_a_journal() {
        let (_temp, backup_root, state_path, game_root) = empty_ctx();
        let backup_dir = backup_dir_for(&backup_root, 4242);
        fs::create_dir_all(backup_dir.join("original")).unwrap();
        fs::write(backup_dir.join("original/game.dll"), b"original").unwrap();
        let error = disable(4242, &backup_root, &state_path, Some(&game_root), false).unwrap_err();
        assert!(error.contains("manual recovery"), "got: {error}");
        // Nothing was touched: the orphan is still there for manual recovery.
        assert!(backup_dir.join("original/game.dll").is_file());
    }

    #[test]
    fn recovery_fingerprint_distinguishes_sibling_from_nested_file() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        for root in [&first, &second] {
            fs::create_dir_all(root.join("a")).unwrap();
            fs::write(root.join("a/b"), b"b sentinel").unwrap();
        }
        fs::write(first.join("c"), b"c sentinel").unwrap();
        fs::write(second.join("a/c"), b"c sentinel").unwrap();
        assert_ne!(fingerprint(&first).unwrap(), fingerprint(&second).unwrap());
        assert_eq!(fs::read(first.join("c")).unwrap(), b"c sentinel");
    }

    /// Mini Unity game already carrying a UCOnline2 deployment.
    fn uco2_game_fixture(root: &Path) {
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
        fs::write(root.join("plugins/playfab_universal.dll"), b"playfab").unwrap();
        fs::write(root.join("plugins/original.dll"), b"original").unwrap();
        fs::write(root.join("version.dll"), b"overlay").unwrap();
    }

    #[test]
    fn missing_journal_requires_confirmation_before_cleaning() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        uco2_game_fixture(&game_root);
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");

        let first = disable(4242, &backup_root, &state_path, Some(&game_root), false).unwrap();

        assert!(matches!(first, DisableOutcome::ConfirmationRequired { .. }));
        assert!(
            game_root.join("union-crax.ini").is_file(),
            "nothing may be deleted before the user confirms"
        );
    }

    #[test]
    fn missing_journal_with_unknown_game_root_preserves_state_record() {
        let temp = tempfile::tempdir().unwrap();
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");
        let mut store = OnlineStateStore::default();
        store
            .upsert(
                crate::online::types::OnlineRecord {
                    app_id: 4242,
                    enabled_at: 1,
                    bundle_version: Some("1.0.0".into()),
                    og_app_id: 4242,
                    spoof_app_id: 480,
                    ini_path: temp.path().join("missing/union-crax.ini"),
                    steam_api_path: temp.path().join("missing/steam_api64.dll"),
                    arch: crate::online::types::GameArch::X64,
                    backends_deployed: vec![],
                    backup_dir: backup_root.join("4242"),
                    overlay_proxy_path: None,
                },
                &state_path,
            )
            .unwrap();

        let result = disable(4242, &backup_root, &state_path, None, false);
        assert!(
            result.is_err(),
            "must refuse to clear state without game_root"
        );
        assert!(
            OnlineStateStore::load(&state_path).get(4242).is_some(),
            "state record must remain intact when game_root is unknown"
        );
    }

    #[test]
    fn confirmed_cleanup_removes_only_known_uco2_files() {
        let temp = tempfile::tempdir().unwrap();
        let game_root = temp.path().join("game");
        uco2_game_fixture(&game_root);
        let backup_root = temp.path().join("backup");
        let state_path = temp.path().join("state.json");

        let outcome = disable(4242, &backup_root, &state_path, Some(&game_root), true).unwrap();

        let DisableOutcome::Done { warning, .. } = outcome else {
            panic!("expected Done, got ConfirmationRequired");
        };
        assert!(
            warning.is_some(),
            "verify-integrity warning must be returned"
        );
        assert!(!game_root.join("union-crax.ini").exists());
        assert!(!game_root.join("plugins/photon_universal.dll").exists());
        assert!(!game_root.join("plugins/playfab_universal.dll").exists());
        assert!(!game_root
            .join("MyGame_Data/Plugins/x86_64/steam_api64.dll")
            .exists());
        assert!(!game_root.join("version.dll").exists());
        assert!(
            game_root.join("plugins/original.dll").is_file(),
            "unrelated files must survive"
        );
        assert!(
            game_root.join("plugins").is_dir(),
            "the plugins dir must stay when it is not empty"
        );
        assert!(!crate::online::foreign::scan(&game_root).uco2);
    }

    #[test]
    fn restore_backup_finishes_when_original_already_matches() {
        let temp = tempfile::tempdir().unwrap();
        let backup_dir = temp.path().join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        let original = temp.path().join("game.dll");
        let backup = backup_dir.join("game.dll");
        fs::write(&original, b"same bytes").unwrap();
        fs::write(&backup, b"same bytes").unwrap();

        restore_backup(&original, &backup, &backup_dir).unwrap();

        assert!(!backup.exists());
        assert_eq!(fs::read(&original).unwrap(), b"same bytes");
    }

    #[test]
    fn restore_backup_keeps_a_real_collision() {
        let temp = tempfile::tempdir().unwrap();
        let backup_dir = temp.path().join("backup");
        fs::create_dir_all(&backup_dir).unwrap();
        let original = temp.path().join("game.dll");
        let backup = backup_dir.join("game.dll");
        fs::write(&original, b"user file").unwrap();
        fs::write(&backup, b"original").unwrap();

        let error = restore_backup(&original, &backup, &backup_dir).unwrap_err();

        assert!(error.contains("collision"), "got: {error}");
        assert_eq!(fs::read(&original).unwrap(), b"user file");
        assert!(backup.is_file());
    }
}
