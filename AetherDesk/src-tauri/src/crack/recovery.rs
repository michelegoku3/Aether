//! Crack recovery inventory: which files were applied, what the originals
//! were, and what is pending. Guards every mutation (`known_content`,
//! `verify_original`) and persists the journal (`load_recovery`,
//! `save_recovery`).
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::backup::GameBackup;
use crate::core::state_io::write_atomic;

use super::hashing::optional_hash;
use super::paths::normalized_relative;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveryFile {
    // True when the target existed before the first tracked application.
    pub(crate) had_original: bool,
    pub(crate) original_sha256: Option<String>,
    pub(crate) applied_sha256: Option<String>,
    pub(crate) pending_sha256: Option<String>,
    // True when a non-crack-only game file already held crack bytes before
    // tracking began, so no clean original backup exists on disk.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) unbacked_original: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RecoveryInventory {
    pub(crate) version: u32,
    pub(crate) files: BTreeMap<String, RecoveryFile>,
}

pub(crate) fn known_content(record: &RecoveryFile, hash: &str) -> bool {
    [
        record.original_sha256.as_deref(),
        record.applied_sha256.as_deref(),
        record.pending_sha256.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|known| known == hash)
}

/// True when the recorded original hash is byte-for-byte identical to the
/// applied or pending crack hash, which means a pre-existing crack file was
/// previously backed up as if it were the original game file.
pub(crate) fn has_poisoned_original(record: &RecoveryFile) -> bool {
    let Some(orig) = record.original_sha256.as_deref() else {
        return false;
    };
    record.applied_sha256.as_deref() == Some(orig) || record.pending_sha256.as_deref() == Some(orig)
}

pub(crate) fn verify_original(path: &Path, record: &RecoveryFile) -> Result<(), String> {
    if optional_hash(path)? != record.original_sha256 {
        return Err(format!(
            "Original backup missing or changed at {}; operation refused",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn load_recovery(backup: &GameBackup, app_id: u32) -> Result<RecoveryInventory, String> {
    let state_path = backup.crack_recovery_path(app_id);
    let state = match fs::read_to_string(&state_path) {
        Ok(content) => {
            let state: RecoveryInventory = serde_json::from_str(&content).map_err(|e| {
                format!("Invalid crack recovery state {}: {e}", state_path.display())
            })?;
            if state.version != 1 {
                return Err("Unsupported crack recovery state version".into());
            }
            state
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // No recovery journal yet: rebuild it from the saved crack tree so
            // an import interrupted before the first save stays recoverable.
            let mut files = BTreeMap::new();
            for path in backup.list_saved_crack_files()? {
                let path = normalized_relative(&path)?;
                let original_sha256 = optional_hash(&backup.original_dir().join(&path))?;
                let applied_sha256 = optional_hash(&backup.crack_dir().join(&path))?;
                if applied_sha256.is_none() {
                    return Err(format!("Saved crack bytes missing for {path}"));
                }
                files.insert(
                    path,
                    RecoveryFile {
                        had_original: original_sha256.is_some(),
                        original_sha256,
                        applied_sha256,
                        pending_sha256: None,
                        unbacked_original: false,
                    },
                );
            }
            RecoveryInventory { version: 1, files }
        }
        Err(error) => {
            return Err(format!(
                "Read crack recovery state {}: {error}",
                state_path.display()
            ))
        }
    };
    for (path, record) in &state.files {
        if record.had_original != record.original_sha256.is_some() {
            return Err("Incomplete original ownership in crack recovery state".into());
        }
        if record.had_original && record.unbacked_original {
            return Err("Conflicting original ownership in crack recovery state".into());
        }
        if normalized_relative(path)? != *path {
            return Err("Non-normalized crack recovery path".into());
        }
        for hash in [
            record.original_sha256.as_ref(),
            record.applied_sha256.as_ref(),
            record.pending_sha256.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("Invalid hash in crack recovery state".into());
            }
        }
    }
    Ok(state)
}

pub(crate) fn save_recovery(
    backup: &GameBackup,
    app_id: u32,
    state: &RecoveryInventory,
) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    write_atomic(&backup.crack_recovery_path(app_id), &bytes)
}

/// Game-relative paths currently applied or pending, in stable order.
#[cfg(test)]
pub(crate) fn applied_paths(backup: &GameBackup, app_id: u32) -> Result<Vec<String>, String> {
    let state = load_recovery(backup, app_id)?;
    Ok(state
        .files
        .iter()
        .filter(|(_, record)| record.applied_sha256.is_some() || record.pending_sha256.is_some())
        .map(|(path, _)| path.clone())
        .collect())
}
