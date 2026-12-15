//! Atomic persistence for `<AetherData>/state/cloud_sync_state.json`.
//!
//! Stores a stable per-installation `machine_id` (UUID v4) and per-AppID sync
//! checkpoints used to detect multi-PC divergence before overwriting saves.

use crate::cloud::types::{CloudError, CloudSyncDirection, SavePathSource};
use crate::core::state_io::write_atomic;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const CLOUD_SYNC_STATE_FILE: &str = "cloud_sync_state.json";
const CLOUD_SYNC_STATE_VERSION: u32 = 1;

/// Metadata describing a detected divergence between local and remote saves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudConflictInfo {
    pub app_id: u32,
    pub local_sha256: String,
    pub local_updated_at: u64,
    pub local_machine_id: String,
    pub remote_sha256: String,
    pub remote_updated_at: u64,
    pub remote_machine_id: String,
}

/// Persisted sync checkpoint for a single Steam AppID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCloudState {
    pub app_id: u32,
    #[serde(default)]
    pub ludusavi_game_name: Option<String>,
    #[serde(default)]
    pub last_synced_sha: Option<String>,
    #[serde(default)]
    pub last_synced_at: Option<u64>,
    #[serde(default)]
    pub last_direction: Option<CloudSyncDirection>,
    #[serde(default)]
    pub pending_conflict: Option<CloudConflictInfo>,
    #[serde(default)]
    pub custom_save_paths: Vec<String>,
    #[serde(default)]
    pub save_source: Option<SavePathSource>,
}

/// Root document stored in `<AetherData>/state/cloud_sync_state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSyncState {
    #[serde(default = "default_version")]
    pub version: u32,
    pub machine_id: String,
    #[serde(default)]
    pub apps: BTreeMap<u32, AppCloudState>,
}

fn default_version() -> u32 {
    CLOUD_SYNC_STATE_VERSION
}

/// Generates a random RFC 4122 UUID v4 string without an extra crate dependency.
pub fn generate_machine_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

impl Default for CloudSyncState {
    fn default() -> Self {
        Self {
            version: CLOUD_SYNC_STATE_VERSION,
            machine_id: generate_machine_id(),
            apps: BTreeMap::new(),
        }
    }
}

pub fn state_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join(CLOUD_SYNC_STATE_FILE)
}

/// Loads `cloud_sync_state.json` from `state_dir`, initializing and persisting
/// a fresh state with a stable `machine_id` if the file does not exist yet.
pub fn load_or_init_state(state_dir: &Path) -> Result<CloudSyncState, CloudError> {
    let path = state_file_path(state_dir);
    if !path.is_file() {
        let fresh = CloudSyncState::default();
        save_state(state_dir, &fresh)?;
        return Ok(fresh);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| CloudError::Io(format!("read {}: {e}", path.display())))?;
    let mut parsed: CloudSyncState = serde_json::from_str(&raw)
        .map_err(|e| CloudError::InvalidData(format!("parse {}: {e}", path.display())))?;
    if parsed.machine_id.trim().is_empty() {
        parsed.machine_id = generate_machine_id();
        save_state(state_dir, &parsed)?;
    }
    Ok(parsed)
}

/// Atomically persists `state` to `<state_dir>/cloud_sync_state.json`.
pub fn save_state(state_dir: &Path, state: &CloudSyncState) -> Result<(), CloudError> {
    let path = state_file_path(state_dir);
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| CloudError::InvalidData(format!("serialize cloud state: {e}")))?;
    write_atomic(&path, &bytes)
        .map_err(|e| CloudError::Io(format!("write {}: {e}", path.display())))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn load_or_init_generates_and_preserves_machine_id() {
        let tmp = TempDir::new().unwrap();
        let first = load_or_init_state(tmp.path()).unwrap();
        assert_eq!(first.machine_id.len(), 36);

        let second = load_or_init_state(tmp.path()).unwrap();
        assert_eq!(first.machine_id, second.machine_id);
    }

    #[test]
    fn app_cloud_state_deserializes_without_custom_save_fields() {
        let json = r#"{
            "appId": 620,
            "ludusaviGameName": "Portal 2",
            "lastSyncedSha": "abc",
            "lastSyncedAt": 123,
            "lastDirection": "backup"
        }"#;
        let parsed: AppCloudState = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.app_id, 620);
        assert!(parsed.custom_save_paths.is_empty());
        assert_eq!(parsed.save_source, None);
    }
}
