//! Tauri IPC adapter for inspecting and cancelling active acquisition jobs.

use crate::application::acquisition::{global_registry, AcquisitionSnapshot};

#[tauri::command]
pub fn get_acquisition_state(app_id: u32) -> Result<Option<AcquisitionSnapshot>, String> {
    Ok(global_registry().snapshot(app_id))
}

#[tauri::command]
pub fn cancel_acquisition(app_id: u32) -> Result<bool, String> {
    Ok(global_registry().cancel(app_id))
}
