use crate::steamless::{
    SteamlessRunRequest, SteamlessRunResult, SteamlessRunner, SteamlessToolLocator,
};
use crate::util::game_resolver::resolve_installed_game;
use std::path::PathBuf;
use tauri_plugin_dialog::{DialogExt, FilePath};

const STEAMLESS_TIMEOUT_SECONDS: u64 = 120;

#[tauri::command]
pub async fn pick_and_run_steamless(
    app: tauri::AppHandle,
    app_id: u32,
) -> Result<SteamlessRunResult, String> {
    let steam_root = crate::commands::command_steam_path(&app)?;
    let game = resolve_installed_game(&app, app_id)?;
    let game_root = PathBuf::from(&game.game_path);
    {
        let root = PathBuf::from(&steam_root);
        let name = game.name.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(&root, app_id, Some(&name))
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))??;
    }

    // Enforce tool presence and exact version before opening the file picker
    // so an outdated or missing bundle is rejected immediately.
    let tool = SteamlessToolLocator::new().locate()?;

    let selected_file = app
        .dialog()
        .file()
        .set_title(format!("Select executable for {}", game.name))
        .set_directory(&game_root)
        .add_filter("Executables", &["exe"])
        .blocking_pick_file();

    let Some(file_path) = selected_file else {
        return Ok(SteamlessRunResult {
            success: false,
            cancelled: true,
            message: "Steamless cancelled.".to_string(),
            exe_path: None,
            backup_path: None,
            stdout_tail: String::new(),
            stderr_tail: String::new(),
        });
    };

    let exe_path = file_path_to_path_buf(file_path)?;
    crate::desk_log_info!(
        "steamless",
        "Running Steamless on executable: {} (game: '{}')",
        exe_path.display(),
        game.name
    );

    let mutation = crate::core::game_mutations::acquire(
        std::path::Path::new(&steam_root),
        app_id,
        "external-tool",
    )
    .await?;
    crate::core::game_mutations::ensure_current_root(&app, std::path::Path::new(&steam_root))?;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = mutation;
        crate::core::steam_process::ensure_game_not_running(
            std::path::Path::new(&steam_root),
            app_id,
            Some(&game.name),
        )?;
        SteamlessRunner::new(tool).run(&SteamlessRunRequest {
            exe_path,
            game_root,
            timeout_seconds: STEAMLESS_TIMEOUT_SECONDS,
        })
    })
    .await
    .map_err(|e| format!("Steamless worker failed: {}", e))?;

    // Rejections that never start the tool must still reach the log.
    let res = match outcome {
        Ok(result) => result,
        Err(error) => {
            crate::desk_log_warn!("steamless", "Steamless run failed: {}", error);
            return Err(error);
        }
    };

    crate::desk_log_info!(
        "steamless",
        "Steamless run finished: success={}, message='{}'",
        res.success,
        res.message
    );
    Ok(res)
}

fn file_path_to_path_buf(file_path: FilePath) -> Result<PathBuf, String> {
    file_path.into_path().map_err(|e| {
        format!(
            "Selected executable path is not a local filesystem path: {}",
            e
        )
    })
}
