//! Tauri IPC commands for inspecting and installing on-demand external tools
//! (Steamless, UCOnline2).

use crate::external_tools::catalog::{inspect_status, ExternalToolId, ExternalToolStatus};
use crate::external_tools::installer::install_tool;

#[tauri::command]
pub fn get_external_tool_status(tool_id: ExternalToolId) -> Result<ExternalToolStatus, String> {
    Ok(inspect_status(tool_id))
}

#[tauri::command]
pub async fn install_external_tool(
    app: tauri::AppHandle,
    tool_id: ExternalToolId,
) -> Result<ExternalToolStatus, String> {
    install_tool(&app, tool_id).await
}
