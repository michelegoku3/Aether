//! Tauri IPC commands for inspecting, installing, and uninstalling on-demand
//! external tools (Steamless, UCOnline2, Ludusavi, rclone).

use crate::external_tools::catalog::{
    inspect_all_statuses, inspect_status, ExternalToolId, ExternalToolStatus,
};
use crate::external_tools::installer::{install_tool, uninstall_tool};

#[tauri::command]
pub fn get_external_tool_status(tool_id: ExternalToolId) -> Result<ExternalToolStatus, String> {
    Ok(inspect_status(tool_id))
}

#[tauri::command]
pub fn get_all_external_tools_status() -> Result<Vec<ExternalToolStatus>, String> {
    Ok(inspect_all_statuses())
}

#[tauri::command]
pub async fn install_external_tool(
    app: tauri::AppHandle,
    tool_id: ExternalToolId,
) -> Result<ExternalToolStatus, String> {
    install_tool(&app, tool_id).await
}

#[tauri::command]
pub async fn uninstall_external_tool(
    tool_id: ExternalToolId,
) -> Result<ExternalToolStatus, String> {
    uninstall_tool(tool_id).await
}
