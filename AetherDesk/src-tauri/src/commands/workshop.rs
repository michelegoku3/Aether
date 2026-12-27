//! Tauri IPC commands for Workshop manifest synchronization.

use crate::workshop::report::WorkshopSyncReport;

/// Scans Steam's appworkshop ACF files and proactively stages missing
/// Workshop manifests through authenticated Hubcap.
#[tauri::command]
pub async fn sync_hubcap_workshop_manifests(
    app: tauri::AppHandle,
    include_subscriptions: bool,
) -> Result<WorkshopSyncReport, String> {
    crate::workshop::sync::sync_hubcap_workshop_manifests(app, include_subscriptions).await
}

/// Explicit single-item entry point used by Workshop UI flows.
#[tauri::command]
pub async fn generate_hubcap_workshop_manifest(
    app: tauri::AppHandle,
    workshop_id: u64,
) -> Result<String, String> {
    crate::workshop::sync::generate_hubcap_workshop_manifest(app, workshop_id).await
}
