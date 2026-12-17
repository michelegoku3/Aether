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
    #[serde(default)]
    pub local_machine_name: Option<String>,
    #[serde(default)]
    pub local_file_count: Option<u64>,
    #[serde(default)]
    pub local_total_bytes: Option<u64>,
    #[serde(default)]
    pub remote_machine_name: Option<String>,
    #[serde(default)]
    pub remote_file_count: Option<u64>,
    #[serde(default)]
    pub remote_total_bytes: Option<u64>,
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
    pub last_synced_aether_sha: Option<String>,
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
    #[serde(default)]
    pub excluded: bool,
}

/// Root document stored in `<AetherData>/state/cloud_sync_state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSyncState {
    #[serde(default = "default_version")]
    pub version: u32,
    pub machine_id: String,
    #[serde(default)]
    pub host_fingerprint: Option<String>,
    #[serde(default)]
    pub apps: BTreeMap<u32, AppCloudState>,
}

fn default_version() -> u32 {
    CLOUD_SYNC_STATE_VERSION
}

/// Returns a human-readable label for the current machine (`COMPUTERNAME` or
/// `HOSTNAME`), falling back to `"This PC"` when unavailable.
pub fn current_machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "This PC".to_string())
}

/// Computes a stable, lowercase fingerprint of the current Windows host + user
/// profile so a portable AetherDesk folder copied to another PC can be detected
/// and isolated from the source PC's sync checkpoints.
pub fn current_host_fingerprint() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let profile = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    format!("{host}|{profile}")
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
            host_fingerprint: Some(current_host_fingerprint()),
            apps: BTreeMap::new(),
        }
    }
}

pub fn state_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join(CLOUD_SYNC_STATE_FILE)
}

/// Loads `cloud_sync_state.json` from `state_dir`, initializing and persisting
/// a fresh state with a stable `machine_id` if the file does not exist yet.
///
/// If the state file carries a `host_fingerprint` from a different PC (e.g. a
/// portable AetherDesk folder copied between machines), rotates `machine_id`
/// and clears per-app sync checkpoints so this PC cannot silently overwrite
/// another PC's cloud saves.
pub fn load_or_init_state(state_dir: &Path) -> Result<CloudSyncState, CloudError> {
    load_or_init_state_for_host(state_dir, &current_host_fingerprint())
}

fn load_or_init_state_for_host(
    state_dir: &Path,
    current_host: &str,
) -> Result<CloudSyncState, CloudError> {
    let path = state_file_path(state_dir);
    if !path.is_file() {
        let fresh = CloudSyncState {
            version: CLOUD_SYNC_STATE_VERSION,
            machine_id: generate_machine_id(),
            host_fingerprint: Some(current_host.to_string()),
            apps: BTreeMap::new(),
        };
        save_state(state_dir, &fresh)?;
        return Ok(fresh);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| CloudError::Io(format!("read {}: {e}", path.display())))?;
    let mut parsed: CloudSyncState = serde_json::from_str(&raw)
        .map_err(|e| CloudError::InvalidData(format!("parse {}: {e}", path.display())))?;
    let mut dirty = false;
    if parsed.machine_id.trim().is_empty() {
        parsed.machine_id = generate_machine_id();
        dirty = true;
    }
    match parsed.host_fingerprint.as_deref() {
        Some(existing_host) if existing_host != current_host => {
            let previous_machine_id = parsed.machine_id.clone();
            parsed.machine_id = generate_machine_id();
            parsed.host_fingerprint = Some(current_host.to_string());
            for app in parsed.apps.values_mut() {
                app.last_synced_sha = None;
                app.pending_conflict = None;
            }
            dirty = true;
            crate::desk_log_info!(
                "cloud",
                "Portable cloud state copied from another host; rotated machine_id ({} -> {}) and cleared sync checkpoints to protect remote saves.",
                previous_machine_id,
                parsed.machine_id
            );
        }
        None => {
            parsed.host_fingerprint = Some(current_host.to_string());
            dirty = true;
        }
        Some(_) => {}
    }
    if dirty {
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

    #[test]
    fn load_or_init_same_host_preserves_machine_id_and_checkpoints() {
        let tmp = TempDir::new().unwrap();
        let mut initial = load_or_init_state_for_host(tmp.path(), "pc-a|c:\\users\\alice").unwrap();
        initial.apps.insert(
            620,
            AppCloudState {
                app_id: 620,
                last_synced_sha: Some("sha-123".to_string()),
                custom_save_paths: vec!["C:/Saves/Portal2".to_string()],
                save_source: Some(SavePathSource::Custom),
                ..Default::default()
            },
        );
        save_state(tmp.path(), &initial).unwrap();

        let reloaded = load_or_init_state_for_host(tmp.path(), "pc-a|c:\\users\\alice").unwrap();
        assert_eq!(reloaded.machine_id, initial.machine_id);
        assert_eq!(
            reloaded.host_fingerprint.as_deref(),
            Some("pc-a|c:\\users\\alice")
        );
        assert_eq!(
            reloaded.apps[&620].last_synced_sha.as_deref(),
            Some("sha-123")
        );
    }

    #[test]
    fn load_or_init_different_host_rotates_machine_id_clears_checkpoints_and_preserves_custom_paths(
    ) {
        let tmp = TempDir::new().unwrap();
        let mut initial = load_or_init_state_for_host(tmp.path(), "pc-a|c:\\users\\alice").unwrap();
        let original_machine_id = initial.machine_id.clone();
        initial.apps.insert(
            620,
            AppCloudState {
                app_id: 620,
                ludusavi_game_name: Some("Portal 2".to_string()),
                last_synced_sha: Some("sha-from-pc-a".to_string()),
                pending_conflict: Some(CloudConflictInfo {
                    app_id: 620,
                    local_sha256: "local".to_string(),
                    local_updated_at: 10,
                    local_machine_id: original_machine_id.clone(),
                    remote_sha256: "remote".to_string(),
                    remote_updated_at: 20,
                    remote_machine_id: "pc-c".to_string(),
                    local_machine_name: None,
                    local_file_count: None,
                    local_total_bytes: None,
                    remote_machine_name: None,
                    remote_file_count: None,
                    remote_total_bytes: None,
                }),
                custom_save_paths: vec!["C:/Saves/Portal2".to_string()],
                save_source: Some(SavePathSource::Custom),
                ..Default::default()
            },
        );
        save_state(tmp.path(), &initial).unwrap();

        let migrated = load_or_init_state_for_host(tmp.path(), "pc-b|c:\\users\\bob").unwrap();
        assert_ne!(migrated.machine_id, original_machine_id);
        assert_eq!(
            migrated.host_fingerprint.as_deref(),
            Some("pc-b|c:\\users\\bob")
        );
        let app = &migrated.apps[&620];
        assert_eq!(app.last_synced_sha, None);
        assert_eq!(app.pending_conflict, None);
        assert_eq!(app.custom_save_paths, vec!["C:/Saves/Portal2"]);
        assert_eq!(app.save_source, Some(SavePathSource::Custom));

        // Persisted to disk so subsequent loads on PC-B keep the rotated ID.
        let reloaded = load_or_init_state_for_host(tmp.path(), "pc-b|c:\\users\\bob").unwrap();
        assert_eq!(reloaded.machine_id, migrated.machine_id);
    }

    #[test]
    fn load_or_init_stamps_missing_host_fingerprint_without_rotating() {
        let tmp = TempDir::new().unwrap();
        let legacy_json = r#"{
            "version": 1,
            "machineId": "11111111-2222-4333-8444-555555555555",
            "apps": {
                "620": {
                    "appId": 620,
                    "lastSyncedSha": "keep-me"
                }
            }
        }"#;
        fs::write(state_file_path(tmp.path()), legacy_json).unwrap();

        let loaded = load_or_init_state_for_host(tmp.path(), "pc-a|c:\\users\\alice").unwrap();
        assert_eq!(loaded.machine_id, "11111111-2222-4333-8444-555555555555");
        assert_eq!(
            loaded.host_fingerprint.as_deref(),
            Some("pc-a|c:\\users\\alice")
        );
        assert_eq!(
            loaded.apps[&620].last_synced_sha.as_deref(),
            Some("keep-me")
        );
    }

    #[test]
    fn cloud_conflict_info_deserializes_without_human_readable_fields() {
        let json = r#"{
            "appId": 620,
            "localSha256": "aaa",
            "localUpdatedAt": 100,
            "localMachineId": "pc-a",
            "remoteSha256": "bbb",
            "remoteUpdatedAt": 200,
            "remoteMachineId": "pc-b"
        }"#;
        let parsed: CloudConflictInfo = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.app_id, 620);
        assert_eq!(parsed.local_machine_name, None);
        assert_eq!(parsed.local_file_count, None);
        assert_eq!(parsed.local_total_bytes, None);
        assert_eq!(parsed.remote_machine_name, None);
        assert_eq!(parsed.remote_file_count, None);
        assert_eq!(parsed.remote_total_bytes, None);
    }

    #[test]
    fn current_machine_name_returns_non_empty_label() {
        let name = current_machine_name();
        assert!(!name.trim().is_empty());
    }
}
