//! Per-game UCOnline2 state persistence.
//!
//! File: `<AetherData>/state/uc_online2.json` — `app_id → OnlineRecord` map.
//! Atomic writes (tmp + rename). The record is an INDEX: the truth is the
//! files on disk (reconciliation lives in `OnlineEngine::status`).

use crate::core::state_io::{lock, quarantine_corrupt_file, write_atomic};
use crate::online::types::OnlineRecord;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// UCOnline2 state file name (used by commands and store — single source).
pub const STATE_FILE: &str = "uc_online2.json";

/// UCOnline2 state store.
#[derive(Debug, Clone, Default)]
pub struct OnlineStateStore {
    records: HashMap<u32, OnlineRecord>,
}

impl OnlineStateStore {
    /// Loads the store from file. Missing or corrupt file → empty store
    /// (never an error: the state is rebuildable from the files on disk).
    /// Corrupt files are quarantined for forensics before falling back.
    pub fn load(path: &Path) -> Self {
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                crate::desk_log_warn!(
                    "online",
                    "Could not read {} at {}: {}",
                    STATE_FILE,
                    path.display(),
                    error
                );
                return Self::default();
            }
        };
        match serde_json::from_str(&content) {
            Ok(store) => store,
            Err(error) => {
                crate::desk_log_warn!(
                    "online",
                    "Corrupt {} at {}: {}",
                    STATE_FILE,
                    path.display(),
                    error
                );
                quarantine_corrupt_file(path, "online", STATE_FILE);
                Self::default()
            }
        }
    }

    fn lock_path(path: &Path) -> PathBuf {
        let mut os = path.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }

    /// State file path under a given AetherDesk data root.
    pub fn state_path(data_root: &Path) -> PathBuf {
        data_root.join("state").join(STATE_FILE)
    }

    pub fn get(&self, app_id: u32) -> Option<&OnlineRecord> {
        self.records.get(&app_id)
    }

    /// Inserts/updates the record under an advisory file lock and saves atomically.
    pub fn upsert(&mut self, record: OnlineRecord, path: &Path) -> Result<(), String> {
        let _guard = lock(&Self::lock_path(path))?;
        let mut fresh = Self::load(path);
        fresh.records.insert(record.app_id, record);
        fresh.save(path)?;
        self.records = fresh.records;
        Ok(())
    }

    /// Removes the record (if present) under an advisory file lock and saves atomically.
    pub fn remove(&mut self, app_id: u32, path: &Path) -> Result<(), String> {
        let _guard = lock(&Self::lock_path(path))?;
        let mut fresh = Self::load(path);
        fresh.records.remove(&app_id);
        fresh.save(path)?;
        self.records = fresh.records;
        Ok(())
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(path, json.as_bytes())
    }
}

impl serde::Serialize for OnlineStateStore {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.records.serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for OnlineStateStore {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let records = HashMap::<u32, OnlineRecord>::deserialize(deserializer)?;
        Ok(Self { records })
    }
}

/// Epoch timestamp (seconds) for `OnlineRecord::enabled_at`.
pub fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_state_is_quarantined_on_load() {
        let temp = tempfile::tempdir().unwrap();
        let state_path = temp.path().join(STATE_FILE);
        std::fs::write(&state_path, "{ not valid json").unwrap();

        let store = OnlineStateStore::load(&state_path);
        assert!(store.get(1234).is_none());

        let has_quarantine = std::fs::read_dir(temp.path())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(has_quarantine, "corrupt state file must be quarantined");
    }
}
