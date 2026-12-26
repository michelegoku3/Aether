//! Shared data types and error definitions for Cloud Saves.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Typed errors produced by Cloud Saves operations.
///
/// The `Display` format preserves machine-parseable prefixes (`STEAM_RUNNING:`,
/// `TOOL_UNAVAILABLE:`, `AUTH_EXPIRED:`, `CONFLICT:`, `GAME_RUNNING:`) expected
/// by the frontend and IPC contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudError {
    ToolUnavailable { tool: String, detail: String },
    AuthExpired(String),
    GameRunning { app_id: u32, detail: String },
    SteamRunning(String),
    Conflict(String),
    Cancelled,
    ProcessFailed { tool: String, detail: String },
    InvalidData(String),
    Io(String),
}

impl fmt::Display for CloudError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolUnavailable { tool, detail } => {
                write!(f, "TOOL_UNAVAILABLE:{tool}: {detail}")
            }
            Self::AuthExpired(detail) => write!(f, "AUTH_EXPIRED:{detail}"),
            Self::GameRunning { app_id, detail } => {
                write!(f, "GAME_RUNNING:{app_id}: {detail}")
            }
            Self::SteamRunning(detail) => write!(f, "STEAM_RUNNING:{detail}"),
            Self::Conflict(detail) => write!(f, "CONFLICT:{detail}"),
            Self::Cancelled => write!(f, "CANCELLED: Operation cancelled by user."),
            Self::ProcessFailed { tool, detail } => write!(f, "{tool} failed: {detail}"),
            Self::InvalidData(detail) => write!(f, "Invalid cloud data: {detail}"),
            Self::Io(detail) => write!(f, "Cloud I/O error: {detail}"),
        }
    }
}

impl std::error::Error for CloudError {}

impl From<CloudError> for String {
    fn from(err: CloudError) -> Self {
        err.to_string()
    }
}

/// Discovery tier that provided the local save paths for a game.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SavePathSource {
    Custom,
    Ludusavi,
    SteamUfs,
    #[default]
    None,
}

/// Origin metadata stored alongside each game's cloud save backup
/// (`saves/.aether_meta/<app_id>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveMachineMeta {
    pub app_id: u32,
    pub ludusavi_game_name: Option<String>,
    pub source_user_profile: String,
    pub source_steam_root: String,
    pub source_account_id: Option<String>,
    pub updated_at: u64,
    pub content_sha256: String,
    pub machine_id: String,
    #[serde(default)]
    pub save_source: SavePathSource,
    #[serde(default)]
    pub custom_save_paths: Vec<String>,
    #[serde(default)]
    pub machine_name: Option<String>,
    #[serde(default)]
    pub file_count: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub game_name: Option<String>,
    #[serde(default)]
    pub has_aether_artifacts: bool,
    #[serde(default)]
    pub aether_sha256: Option<String>,
}

/// Local machine paths and active Steam account used to synthesize redirects
/// when restoring saves created on another PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMachineContext {
    pub user_profile: String,
    pub steam_root: String,
    pub account_id: Option<String>,
}

/// Streaming transfer progress parsed from `rclone --use-json-log --stats=500ms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudTransferProgress {
    pub app_id: Option<u32>,
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub current_file: Option<String>,
}

/// Explicit stage of a running or finished `cloud_sync_all` batch.
///
/// Serialized to the exact user-facing labels displayed by `BackupView` so the
/// wire contract stays stable while Rust enforces an explicit state enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatchStage {
    #[serde(rename = "Fetching remote index...")]
    FetchingRemoteIndex,
    #[serde(rename = "Scanning games...")]
    ScanningGames,
    #[serde(rename = "Syncing game...")]
    SyncingGame,
    #[serde(rename = "Cancelled")]
    Cancelled,
    #[serde(rename = "Completed")]
    Completed,
}

impl BatchStage {
    pub const fn as_log_str(self) -> &'static str {
        match self {
            Self::FetchingRemoteIndex => "fetching_remote_index",
            Self::ScanningGames => "scanning_games",
            Self::SyncingGame => "syncing_game",
            Self::Cancelled => "cancelled",
            Self::Completed => "completed",
        }
    }
}

/// Live batch progress emitted during `cloud_sync_all`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSyncBatchProgress {
    pub active: bool,
    pub completed: usize,
    pub total: usize,
    pub current_app_id: Option<u32>,
    pub current_stage: BatchStage,
    pub synced: usize,
    pub conflicts: usize,
    pub failed: usize,
    pub cancelled: bool,
}

/// Direction of a completed or pending sync operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSyncDirection {
    Backup,
    Restore,
}

/// User-selected conflict resolution strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudConflictResolution {
    KeepLocal,
    UseRemote,
}

/// High-level cloud sync status for an AppID derived from remote metadata and
/// local sync checkpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSyncStatus {
    UpToDate,
    CloudNewer,
    LocalOnly,
    Conflict,
    Unknown,
}

/// Remote metadata and classified sync status for a single AppID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAppStatus {
    pub app_id: u32,
    pub status: CloudSyncStatus,
    pub remote_updated_at: Option<u64>,
    pub remote_machine_name: Option<String>,
    pub remote_machine_id: Option<String>,
    pub remote_file_count: Option<u64>,
    pub remote_total_bytes: Option<u64>,
    pub remote_sha256: Option<String>,
    #[serde(default)]
    pub remote_game_name: Option<String>,
    #[serde(default)]
    pub has_remote_artifacts: bool,
    #[serde(default)]
    pub remote_aether_sha256: Option<String>,
}

/// Pure 3-way smart sync decision for a single game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SmartSyncDecision {
    Backup,
    Restore,
    UpToDate,
    Conflict,
}

/// Terminal outcome phase of a per-app cloud sync attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppSyncPhase {
    BlockedGameRunning,
    BlockedSteamRunning,
    Conflict,
    Synced,
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_machine_meta_deserializes_without_new_optional_fields() {
        let json = r#"{
            "appId": 3618390,
            "ludusaviGameName": "Portal 2",
            "sourceUserProfile": "C:/Users/Alice",
            "sourceSteamRoot": "C:/Steam",
            "sourceAccountId": "123",
            "updatedAt": 1700000000,
            "contentSha256": "deadbeef",
            "machineId": "pc-a"
        }"#;
        let parsed: SaveMachineMeta = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.app_id, 3618390);
        assert_eq!(parsed.save_source, SavePathSource::None);
        assert!(parsed.custom_save_paths.is_empty());
        assert_eq!(parsed.machine_name, None);
        assert_eq!(parsed.file_count, None);
        assert_eq!(parsed.total_bytes, None);
    }

    #[test]
    fn batch_stage_serializes_to_expected_ui_labels() {
        assert_eq!(
            serde_json::to_string(&BatchStage::FetchingRemoteIndex).unwrap(),
            r#""Fetching remote index...""#
        );
        assert_eq!(
            serde_json::to_string(&BatchStage::ScanningGames).unwrap(),
            r#""Scanning games...""#
        );
        assert_eq!(
            serde_json::to_string(&BatchStage::SyncingGame).unwrap(),
            r#""Syncing game...""#
        );
        assert_eq!(
            serde_json::to_string(&BatchStage::Cancelled).unwrap(),
            r#""Cancelled""#
        );
        assert_eq!(
            serde_json::to_string(&BatchStage::Completed).unwrap(),
            r#""Completed""#
        );
    }
}
