#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use tauri::Manager;

mod achievements;
mod application;
mod cloud;
mod commands;
mod core;
mod crack;
mod dlc;
mod external_tools;
mod game_info;
mod local;
mod manifest;
mod online;
mod providers;
mod steam;
mod steamless;
mod store;
mod updater;
mod util;
mod workshop;

#[cfg(test)]
mod tests;

// Declarative Tauri command registration keeps the IPC surface in one place.
#[allow(clippy::too_many_lines)]
fn main() {
    // Portable helper entry points (no UI window). Must run before Tauri setup.
    //   --apply-update <staging> <install_root>
    //   --uninstall-desk <install_root> (--delete-user-data | --keep-user-data)
    if let Some(code) = try_run_apply_update() {
        std::process::exit(code);
    }
    if let Some(code) = try_run_uninstall_desk() {
        std::process::exit(code);
    }
    if let Some(code) = try_run_cloud_sync_app() {
        std::process::exit(code);
    }
    if let Some(code) = try_run_sidecar_add() {
        std::process::exit(code);
    }
    // When relaunched with UAC (`relaunch_as_admin`), wait for the unelevated
    // parent process to exit so `tauri_plugin_single_instance` does not bounce
    // the new elevated instance back to the dying one.
    if let Some(parent_pid) = crate::core::elevation::parse_wait_pid_arg(std::env::args()) {
        crate::core::elevation::wait_for_parent_pid(
            parent_pid,
            crate::core::elevation::RELAUNCH_WAIT_TIMEOUT,
        );
    }

    tauri::Builder::default()
        // One Desk per session: every mutation lock in `core::game_mutations`
        // is process-local, so a second instance would bypass them and race
        // on staging, backups and the same Steam tree. The helper entry points
        // above already returned, so `--apply-update` and the uninstaller are
        // never blocked by this guard.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|_window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                // Log only: the frontend `onCloseRequested` guard owns `preventDefault()`
                // and displays the user-facing warning toast.
                if let Some(active) = crate::core::op_gate::active() {
                    crate::desk_log_warn!(
                        "lifecycle",
                        "sm=op_gate event=close_requested_while_active active={} label=\"{}\"",
                        active.as_str(),
                        active.display_label()
                    );
                }
            }
        })
        .setup(|app| {
            // The setup thread runs before the event loop accepts commands, so
            // everything measured here delays the first interactive frame.
            let setup_started = std::time::Instant::now();
            // Initialize the session logger (rotates desk.log -> desk.log.last on startup).
            crate::core::logger::init(app.handle());
            let logger_ms = setup_started.elapsed().as_millis();
            // UCOnline2 appends to %TEMP%\uc_online2.log while games run; remove it
            // at startup so the log shown/exported by AetherDesk is always clean
            // (UCO2 recreates it automatically on the next game launch).
            crate::commands::logs::clear_uco2_log_file();
            // Clear any leftover artifacts from an interrupted portable self-update.
            crate::updater::desk::cleanup_stale_artifacts();
            let cleanup_ms = setup_started.elapsed().as_millis();
            // Only the migrations a command can depend on stay here (settings
            // policy, appearance seeding, Steam path adoption, the DLL bridge).
            // Shell integration runs after the window is interactive, in
            // `run_deferred_startup_tasks`.
            crate::core::migration::run_critical_startup_migrations(app.handle());
            let migrations_ms = setup_started.elapsed().as_millis();
            // One snapshot feeds every startup consumer: constructing a second
            // SettingsManager would repeat the migration probe and file lock.
            let settings = crate::core::settings::SettingsManager::new(app.handle()).load();
            let settings_ms = setup_started.elapsed().as_millis();
            // Steam process monitor (single shared poller): keeps is_steam_running
            // O(1) and pushes `steam://runtime-state` to the UI only on changes
            // (Sidebar Start/Restart label, per-game guards, ...).
            crate::core::steam_monitor::start(app.handle().clone());
            let steam_monitor_ms = setup_started.elapsed().as_millis();
            // One native watcher owns external stplug-in changes for the entire
            // process. In-app operations use the same coordinator so the React
            // Library always performs the canonical full Refresh scan.
            app.manage(crate::core::library_events::LibraryWatchController::start(
                app.handle().clone(),
                settings.steam_path.clone(),
            ));
            let watcher_ms = setup_started.elapsed().as_millis();
            // Lua/manifest backup sync (background, non-blocking): mirror every .lua in
            // stplug-in into backup/<app_id>/lua, then copy every referenced
            // depotcache manifest that is not already in that backup. Missing
            // Lua backups are created and changed ones are archived in history/.
            {
                let steam_path = settings.steam_path;
                tauri::async_runtime::spawn(async move {
                    let report = tauri::async_runtime::spawn_blocking(move || {
                        crate::core::backup::sync_lua_backups_from_stplug_in(
                            std::path::Path::new(&steam_path),
                        )
                    })
                    .await;
                    if let Ok(report) = report {
                        if report.created > 0 || report.updated > 0 || report.manifests_copied > 0 || report.manifest_errors > 0 {
                            crate::desk_log_info!(
                                "backup",
                                "Startup Lua/manifest backup sync: {} Lua scanned, {} created, {} updated, {} unchanged, {} skipped; manifests: {} copied, {} unchanged, {} missing, {} errors",
                                report.scanned, report.created, report.updated,
                                report.unchanged, report.skipped, report.manifests_copied,
                                report.manifests_unchanged, report.manifests_missing,
                                report.manifest_errors
                            );
                        } else {
                            crate::desk_log_debug!(
                                "backup",
                                "Startup Lua/manifest backup sync: everything up to date ({} Lua scanned, {} unchanged, {} skipped; {} manifests unchanged, {} missing)",
                                report.scanned, report.unchanged, report.skipped,
                                report.manifests_unchanged, report.manifests_missing
                            );
                        }
                    }
                });
            }
            // Steam-change synchronizer: reacts to ACF/Lua/Workshop changes
            // with local work only (pin realignment + backup, local-first
            // repairs, Workshop staging). Game-update interception and
            // on-demand manifest generation stay with AetherDLL; this monitor
            // never downloads game packages.
            crate::core::hubcap_update_monitor::start(app.handle().clone());
            // Push channel for the saved Hubcap key verdict: the startup usage
            // check and every provider auth failure publish through it.
            crate::providers::hubcap::key_status::init(app.handle().clone());
            let hubcap_monitor_ms = setup_started.elapsed().as_millis();
            // Icon only: the shell-shortcut sync spawns PowerShell and belongs
            // to the deferred pass. Saving a new icon still syncs synchronously
            // through the command path.
            if let Err(e) = crate::core::custom_css::apply_window_icon_only(app.handle()) {
                crate::desk_log_warn!("startup", "Window icon apply failed: {e}");
            }
            let icon_ms = setup_started.elapsed().as_millis();
            crate::desk_log_info!(
                "startup",
                "Critical setup finished in {} ms (logger {}, cleanup {}, migrations {}, settings {}, steam-monitor {}, watcher {}, hubcap-monitor {}, icon {}); deferred startup work queued",
                setup_started.elapsed().as_millis(),
                logger_ms,
                cleanup_ms,
                migrations_ms,
                settings_ms,
                steam_monitor_ms,
                watcher_ms,
                hubcap_monitor_ms,
                icon_ms
            );
            {
                let deferred_app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let started = std::time::Instant::now();
                    let blocking_app = deferred_app.clone();
                    let joined = tauri::async_runtime::spawn_blocking(move || {
                        crate::core::migration::run_deferred_startup_tasks(&blocking_app);
                    })
                    .await;
                    match joined {
                        Ok(()) => crate::desk_log_info!(
                            "startup",
                            "Deferred startup work finished in {} ms",
                            started.elapsed().as_millis()
                        ),
                        Err(error) => crate::desk_log_warn!(
                            "startup",
                            "Deferred startup work aborted after {} ms: {}",
                            started.elapsed().as_millis(),
                            error
                        ),
                    }
                    // After the window is interactive: fill the Store front
                    // cache once, so the first click on Store reads a fresh
                    // entry instead of waiting on the Steam store front.
                    crate::application::store::warm_store_front(&deferred_app).await;
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::settings::get_settings,
            commands::settings::get_settings_health,
            commands::settings::get_steam_accounts,
            commands::settings::save_settings,
            commands::settings::reset_settings_to_defaults,
            commands::settings::validate_hubcap_key,
            commands::settings::get_hubcap_usage,
            commands::settings::get_luatools_auth_status,
            commands::settings::get_luatools_usage,
            commands::settings::sign_in_luatools,
            commands::settings::cancel_luatools_sign_in,
            commands::settings::sign_in_luatools_with_code,
            commands::settings::sign_out_luatools,
            commands::settings::clear_app_caches,
            commands::settings::open_webview_devtools,
            commands::settings::close_webview_devtools,
            commands::custom_css::get_custom_css,
            commands::custom_css::get_custom_css_path,
            commands::custom_css::get_personal_wallpaper_path,
            commands::custom_css::get_personal_wallpaper_data_uri,
            commands::custom_css::ensure_custom_css,
            commands::fs::reveal_in_file_manager,
            commands::custom_css::get_appearance_assets,
            commands::custom_css::pick_theme_file,
            commands::custom_css::pick_wallpaper_file,
            commands::custom_css::pick_icon_file,
            commands::custom_css::apply_window_icon,
            commands::crack::pick_crack_files,
            commands::crack::apply_crack,
            commands::crack::get_crack_status,
            commands::crack::remove_applied_crack,
            commands::dlc::list_dlc_target_games,
            commands::dlc::get_game_dlcs,
            commands::dlc::apply_lua_dlcs,
            commands::dlc::toggle_lua_dlc,
            commands::dlc::remove_lua_dlc,
            commands::dlc::probe_luatools_dlc,
            commands::dlc::install_dlc_unlocker,
            commands::dlc::uninstall_dlc_unlocker,
            commands::local::pick_local_files,
            commands::local::pick_local_folder,
            commands::local::install_local_game,
            commands::local::install_bulk_local,
            commands::antivirus::get_antivirus_exclusion_done,
            commands::antivirus::acknowledge_antivirus_exclusion,
            commands::antivirus::apply_antivirus_exclusion,
            commands::antivirus::open_windows_security,
            commands::antivirus::open_app_folder,
            commands::store::suggest_store_games,
            commands::store::search_store,
            commands::store::get_cached_store_search,
            commands::store::get_trending_store_games,
            commands::store::check_denuvo_bulk,
            commands::store::check_luatools_availability_bulk,
            commands::store::trigger_hubcap_download,
            commands::store::trigger_depotbox_download,
            commands::store::trigger_luatools_download,
            commands::store::trigger_ryuu_download,
            commands::store::prepare_specific_version_download,
            commands::store::prepare_depotbox_specific_version_download,
            commands::store::prepare_luatools_specific_version_download,
            commands::store::prepare_ryuu_specific_version_download,
            commands::acquisition::get_acquisition_state,
            commands::acquisition::cancel_acquisition,
            commands::workshop::generate_hubcap_workshop_manifest,
            commands::workshop::sync_hubcap_workshop_manifests,
            commands::manifests::sync_hubcap_game_manifest,
            commands::manifests::export_game_bundle,
            commands::monitor::get_hubcap_monitor_status,
            commands::library::get_installed_library_games,
            commands::library::get_library_change_revision,
            commands::library::warm_library_game_cache,
            commands::library::open_steamdb_depots,
            commands::home_links::open_home_resource,
            commands::game_info::get_game_info,
            commands::achievements::get_game_achievements,
            commands::achievements::save_game_achievements,
            commands::achievements::dismiss_achievements_save_warning,
            commands::external_tools::get_external_tool_status,
            commands::external_tools::install_external_tool,
            commands::steamless::pick_and_run_steamless,
            commands::online::get_online_status,
            commands::online::get_online_preferences,
            commands::online::clear_online_preferences,
            commands::online::is_uco2_active,
            commands::online::inspect_foreign_online,
            commands::online::plan_online,
            commands::online::enable_online,
            commands::online::disable_online,
            commands::online::clean_online_conflicts,
            commands::library::get_installed_lua_manifest_rows,
            commands::library::get_lua_game_update_state,
            commands::library::get_lua_game_update_states,
            commands::library::set_lua_game_updates_enabled,
            commands::library::remove_lua_game_from_library,
            commands::library::apply_specific_version_edits,
            commands::steam::close_steam,
            commands::steam::restart_steam,
            commands::steam::repair_appinfo_cache,
            commands::steam::reset_game_update_state,
            commands::steam::clear_game_download_staging,
            commands::steam::start_steam,
            commands::steam::is_dll_installed,
            commands::steam::is_steam_blocked,
            commands::steam::check_steam_client_update,
            commands::steam::is_steam_running,
            commands::steam::is_game_running,
            commands::steam::probe_steam_running,
            commands::steam::block_steam_updates,
            commands::steam::unblock_steam_updates,
            commands::steam::downgrade_steam_client,
            commands::steam::get_aetheronline,
            commands::steam::set_aetheronline,
            commands::steam::get_aether_showonline,
            commands::steam::set_aether_showonline,
            commands::steam::get_aether_excluded,
            commands::steam::set_aether_excluded,
            commands::steam::get_presence_default_mode,
            commands::steam::set_presence_default_mode,
            commands::steam::get_manifest_restore_enabled,
            commands::steam::set_manifest_restore_enabled,
            commands::steam::pick_steam_folder,
            commands::steam::check_steam_path,
            commands::steam::detect_steam_path,
            commands::aether_dll::get_installed_dll_version,
            commands::aether_dll::check_aether_dll_update,
            commands::aether_dll::install_aether_dll,
            commands::aether_dll::uninstall_aether_dll,
            commands::aether_dll::reset_aether_steam_path,
            commands::aether_dll::probe_aether_steam_residuals,
            commands::aether_desk::create_desktop_shortcut,
            commands::aether_desk::get_install_location_status,
            commands::aether_desk::get_desk_version,
            commands::aether_desk::is_running_elevated,
            commands::aether_desk::relaunch_as_admin,
            commands::aether_desk::check_aether_desk_update,
            commands::aether_desk::install_aether_desk_update,
            commands::aether_desk::restore_stable_desk,
            commands::aether_desk::uninstall_aether_desk,
            commands::logs::get_recent_log_lines,
            commands::logs::clear_session_log,
            commands::logs::export_logs_bundle,
            commands::logs::export_log_source,
            commands::logs::set_session_log_level,
            commands::logs::log_frontend_event,
            commands::cloud::cloud_get_status,
            commands::cloud::cloud_configure_provider,
            commands::cloud::cloud_cancel_auth,
            commands::cloud::cloud_cancel_sync,
            commands::cloud::cloud_test_connection,
            commands::cloud::cloud_disconnect_provider,
            commands::cloud::cloud_open_backup_root,
            commands::cloud::cloud_export_backup_archive,
            commands::cloud::cloud_import_backup_archive,
            commands::cloud::cloud_backup_game,
            commands::cloud::cloud_restore_game,
            commands::cloud::cloud_sync_all,
            commands::cloud::cloud_fetch_remote_status,
            commands::cloud::cloud_smart_sync_game,
            commands::cloud::cloud_list_backup_games,
            commands::cloud::cloud_set_custom_save_paths,
            commands::cloud::cloud_set_game_excluded,
            commands::cloud::cloud_pick_save_folder,
            commands::cloud::cloud_open_save_folder,
            commands::cloud::cloud_list_safety_backups,
            commands::cloud::cloud_restore_safety_backup,
            commands::window::force_close_window,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// Handles the `--apply-update <staging> <install_root>` invocation used by the
/// portable self-updater. Returns `Some(exit_code)` when the flag is present
/// (the process should terminate with that code), `None` otherwise.
// CLI error output before logger/GUI init.
#[allow(clippy::print_stderr)]
fn try_run_apply_update() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let position = args.iter().position(|arg| arg == "--apply-update")?;
    let (Some(staging), Some(install_root_arg)) = (args.get(position + 1), args.get(position + 2))
    else {
        eprintln!("Usage: AetherDesk.exe --apply-update <staging> <install_root>");
        return Some(2);
    };
    let install_root = std::path::Path::new(install_root_arg);
    // The helper is a copy living in %TEMP%: log into the installation it is
    // updating, or the apply failures are written where nobody reads them. A
    // relative path is refused rather than resolved against the current
    // directory, which would create an AetherData folder wherever the helper
    // happened to start.
    if install_root.is_absolute() {
        crate::core::logger::init_at(install_root);
    }
    Some(crate::updater::desk::run_apply_update(
        std::path::Path::new(staging),
        install_root,
    ))
}

/// Handles `--uninstall-desk <install_root> (--delete-user-data|--keep-user-data)`.
/// Default is keep user data unless `--delete-user-data` is explicit.
// CLI error output before logger/GUI init.
#[allow(clippy::print_stderr)]
fn try_run_uninstall_desk() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let position = args.iter().position(|arg| arg == "--uninstall-desk")?;
    let Some(install_root) = args.get(position + 1) else {
        eprintln!(
            "Usage: AetherDesk.exe --uninstall-desk <install_root> (--delete-user-data|--keep-user-data)"
        );
        return Some(2);
    };
    let delete_user_data = args.iter().any(|arg| arg == "--delete-user-data");
    Some(crate::updater::desk::run_uninstall(
        std::path::Path::new(install_root),
        delete_user_data,
    ))
}

/// Handles `--cloud-sync-app <app_id>` invoked by `AetherDLL` when a managed
/// game exits. Runs headless before the GUI single-instance guard.
// CLI error output before logger/GUI init.
#[allow(clippy::print_stderr)]
fn try_run_cloud_sync_app() -> Option<i32> {
    match crate::cloud::headless::parse_cloud_sync_app_arg(std::env::args())? {
        Ok(app_id) => Some(crate::cloud::headless::run_headless_cloud_sync(app_id)),
        Err(err) => {
            eprintln!("{err}");
            Some(2)
        }
    }
}

/// Handles `--sidecar-add <app_id>` invoked by `AetherDLL` when the user clicks
/// the Steam Store "Add" button. Runs headless before the GUI single-instance
/// guard and streams NDJSON progress to stdout.
// CLI error output before logger/GUI init.
#[allow(clippy::print_stderr)]
fn try_run_sidecar_add() -> Option<i32> {
    match crate::application::store::sidecar::parse_sidecar_add_arg(std::env::args())? {
        Ok(app_id) => Some(crate::application::store::sidecar::run_headless_sidecar_add(app_id)),
        Err(err) => {
            eprintln!("{err}");
            Some(2)
        }
    }
}
