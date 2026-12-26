use super::command_steam_path;
use crate::core::paths::LocalAppPaths;
use crate::core::settings::{
    cache_version_with_currency, load_settings, steam_country_code_for_currency,
};
use crate::game_info::cache::GameInfoCache;
use crate::manifest::pins::{
    pins_from_rows, DepotManifestPin, LuaManifestEdit, LuaManifestPins, LuaManifestRow,
};
use crate::steam::app_names::SteamAppNameResolver;
use crate::steam::compat::SteamCompat;
use crate::steam::library::{InstalledSteamGame, SteamLibraryScanner};
use crate::steam::store_items;
use crate::util::browser::open_external_url;

fn is_library_capsule_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.contains("library_capsule") || lower.contains("library_600x900"))
        && !lower.contains("hero")
}

#[tauri::command]
pub async fn get_installed_library_games(
    app: tauri::AppHandle,
) -> Result<Vec<InstalledSteamGame>, String> {
    let settings = load_settings(&app);
    // Unconfigured Steam shows an empty Library; a *misconfigured* one is a
    // real error so the UI shows "path is wrong" instead of "0 games found".
    let steam_root = match crate::steam::resolve::resolve_steam_path(&settings.steam_path) {
        Ok(root) => root,
        Err(crate::steam::resolve::SteamPathError::Empty) => return Ok(Vec::new()),
        Err(error) => return Err(error.message(&settings.steam_path)),
    };

    crate::desk_log_info!(
        "library",
        "Scanning Steam library for Lua games (steam_path='{}')",
        steam_root.display()
    );
    let store_currency = settings.store_currency.clone();
    // Scanning (appmanifest + stplug-in) is synchronous I/O: keep it off the
    // tokio runtime, otherwise every rescan (watcher ones included) would
    // block the app's async tasks.
    let scanner = SteamLibraryScanner::new(steam_root);
    let mut games = tauri::async_runtime::spawn_blocking(move || scanner.scan_installed_games())
        .await
        .map_err(|e| format!("Library scan task failed: {e}"))?;

    // UI-critical path: use persistent cache first; if any app names are missing
    // on first start, resolve them immediately so Library and Home search render
    // with real game names instead of raw App IDs.
    let cache_dir = LocalAppPaths::data_root().join("cache");
    let resolver = SteamAppNameResolver::new(&cache_dir);
    let app_ids: Vec<u32> = games.iter().map(|game| game.id).collect();
    let mut names = resolver.cached_names(app_ids.clone());
    if names.len() < app_ids.len() {
        names = resolver.resolve_names(app_ids.clone()).await;
    }
    let mut image_urls = resolver.cached_image_urls(app_ids.clone());
    let mut hero_image_urls = resolver.cached_hero_image_urls(app_ids.clone());

    // First launch / after cache wipe: do not paint guessed CDN paths
    // (library_600x900.jpg, header.jpg, …). Those 404 or look like heroes.
    // appdetails `capsule_image` is a wide store banner — also not a library
    // capsule. The GetItems batch used after restart has the hashed
    // library_capsule; call it now so the first paint is correct.
    let missing_covers: Vec<u32> = app_ids
        .iter()
        .copied()
        .filter(|app_id| {
            image_urls
                .get(app_id)
                .map(|url| !is_library_capsule_url(url))
                .unwrap_or(true)
        })
        .collect();
    if !missing_covers.is_empty() {
        let country = steam_country_code_for_currency(&store_currency);
        crate::desk_log_info!(
            "library",
            "Fetching Steam GetItems capsules for {} uncached App ID(s) (country={})",
            missing_covers.len(),
            country
        );
        let metas = store_items::fetch_store_items_for_country(missing_covers, country).await;
        resolver.merge_image_urls(metas.iter().filter_map(|(app_id, meta)| {
            meta.library_capsule_url.clone().map(|url| (*app_id, url))
        }));
        resolver.merge_hero_image_urls(
            metas
                .into_iter()
                .filter_map(|(app_id, meta)| meta.hero_image_url.map(|url| (app_id, url))),
        );
        image_urls = resolver.cached_image_urls(app_ids.clone());
        hero_image_urls = resolver.cached_hero_image_urls(app_ids.clone());
    }

    for game in &mut games {
        if let Some(name) = names.get(&game.id) {
            game.name = name.clone();
        }
        if let Some(image_url) = image_urls
            .get(&game.id)
            .filter(|url| is_library_capsule_url(url))
        {
            game.image_url = image_url.clone();
        } else {
            game.image_url.clear();
        }
        if let Some(hero_image_url) = hero_image_urls.get(&game.id) {
            game.hero_image_url = hero_image_url.clone();
        } else {
            game.hero_image_url.clear();
        }
    }

    games.sort_by_key(|a| a.name.to_lowercase());
    let info_cache_version =
        cache_version_with_currency(&app.package_info().version.to_string(), &store_currency);
    GameInfoCache::new(&cache_dir, info_cache_version).merge_library_games(&games);
    crate::desk_log_info!(
        "library",
        "Library scan completed: returned {} installed Lua game(s)",
        games.len()
    );
    Ok(games)
}

#[tauri::command]
pub async fn warm_library_game_cache(
    app: tauri::AppHandle,
    app_ids: Vec<u32>,
) -> Result<usize, String> {
    // The caller already scanned the library; this command must not walk every
    // ACF again just to discover the same App IDs.
    if app_ids.is_empty() {
        return Ok(0);
    }

    let settings = load_settings(&app);
    crate::desk_log_info!(
        "library",
        "Starting background metadata cache warm-up for {} installed game App ID(s)",
        app_ids.len()
    );
    let cache_dir = LocalAppPaths::data_root().join("cache");
    let resolver = SteamAppNameResolver::new(&cache_dir);
    let names = resolver.resolve_names(app_ids.clone()).await;
    let country = steam_country_code_for_currency(&settings.store_currency);
    let metas = store_items::fetch_store_items_for_country(app_ids, country).await;
    let meta_values: Vec<(u32, store_items::StoreItemMeta)> = metas.into_iter().collect();
    resolver.merge_image_urls(
        meta_values.iter().filter_map(|(app_id, meta)| {
            meta.library_capsule_url.clone().map(|url| (*app_id, url))
        }),
    );
    resolver.merge_hero_image_urls(
        meta_values
            .into_iter()
            .filter_map(|(app_id, meta)| meta.hero_image_url.map(|url| (app_id, url))),
    );

    crate::desk_log_info!(
        "library",
        "Background metadata cache warm-up complete: {} name(s) cached",
        names.len()
    );
    Ok(names.len())
}

#[tauri::command]
pub fn open_steamdb_depots(app_id: u32) -> Result<(), String> {
    if app_id == 0 {
        return Err("A valid Steam App ID is required".to_string());
    }

    crate::desk_log_info!(
        "library",
        "Opening SteamDB depots page for {}",
        crate::core::logger::format_appid(app_id)
    );
    let url = format!("https://steamdb.info/app/{}/depots/", app_id);
    open_external_url(&url)
}

#[tauri::command]
pub fn get_installed_lua_manifest_rows(
    app: tauri::AppHandle,
    app_id: u32,
) -> Result<Vec<LuaManifestRow>, String> {
    let steam_path = command_steam_path(&app)?;
    crate::desk_log_debug!(
        "library",
        "Reading installed Lua manifest rows for {} from '{}'",
        crate::core::logger::format_appid(app_id),
        steam_path
    );
    // Tolerant read: this feeds the version editor, which must open even when
    // the Lua contains a malformed setManifestid line — that line is exactly
    // what the user may be there to fix. Malformed lines come back as rows
    // carrying `issue`, so the editor can mark and repair them; writing is
    // still gated by `validate_content`.
    let pins = LuaManifestPins::new(steam_path.clone(), app_id);
    let mut rows = pins.editor_rows_from_file()?;
    crate::steam::appinfo::annotate_manifest_rows(
        std::path::Path::new(&steam_path),
        app_id,
        &mut rows,
    );
    if let Some(issue) = rows.iter().find_map(|row| row.issue.as_ref()) {
        crate::desk_log_warn!(
            "library",
            "Lua for {} contains {} malformed setManifestid line(s); first at line {} ({})",
            crate::core::logger::format_appid(app_id),
            rows.iter().filter(|row| row.issue.is_some()).count(),
            issue.line,
            issue.problem.reason()
        );
    }
    Ok(rows)
}

/// Last backend Library invalidation revision.
///
/// The React provider primarily receives pushed `library://lua-changed` events.
/// It reads this atomic value only as a low-cost recovery path for a WebView
/// that misses a native push; this command never scans Steam or the filesystem.
#[tauri::command]
pub fn get_library_change_revision(app: tauri::AppHandle) -> u64 {
    crate::core::library_events::current_library_change_revision(&app)
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LuaGameUpdateStateEntry {
    pub app_id: u32,
    pub updates_enabled: bool,
    pub has_pins: bool,
}

pub(crate) fn read_update_states_for_apps(
    steam_path: &str,
    app_ids: &[u32],
) -> Vec<LuaGameUpdateStateEntry> {
    app_ids
        .iter()
        .copied()
        .map(|app_id| {
            let lua = LuaManifestPins::new(steam_path.to_string(), app_id);
            match lua.read_lua() {
                Ok(content) => {
                    let has_pins = !LuaManifestPins::rows_from_content(&content).is_empty();
                    let updates_enabled = has_pins && lua.updates_are_enabled().unwrap_or(false);
                    LuaGameUpdateStateEntry {
                        app_id,
                        updates_enabled,
                        has_pins,
                    }
                }
                Err(_) => LuaGameUpdateStateEntry {
                    app_id,
                    updates_enabled: false,
                    has_pins: false,
                },
            }
        })
        .collect()
}

#[tauri::command]
pub fn get_lua_game_update_state(app: tauri::AppHandle, app_id: u32) -> Result<bool, String> {
    let steam_path = command_steam_path(&app)?;
    crate::desk_log_debug!(
        "library",
        "Checking update state for {} in '{}'",
        crate::core::logger::format_appid(app_id),
        steam_path
    );
    LuaManifestPins::new(steam_path, app_id).updates_are_enabled()
}

#[tauri::command]
pub fn get_lua_game_update_states(
    app: tauri::AppHandle,
    app_ids: Vec<u32>,
) -> Result<Vec<LuaGameUpdateStateEntry>, String> {
    let steam_path = command_steam_path(&app)?;
    crate::desk_log_debug!(
        "library",
        "Checking batch update states for {} app(s) in '{}'",
        app_ids.len(),
        steam_path
    );
    Ok(read_update_states_for_apps(&steam_path, &app_ids))
}

#[tauri::command]
pub fn set_lua_game_updates_enabled(
    app: tauri::AppHandle,
    app_id: u32,
    enabled: bool,
) -> Result<String, String> {
    let steam_path = command_steam_path(&app)?;
    let _mutation = crate::core::game_mutations::try_acquire(
        std::path::Path::new(&steam_path),
        app_id,
        "set_lua_game_updates_enabled",
    )?;
    crate::core::steam_process::ensure_game_not_running(
        std::path::Path::new(&steam_path),
        app_id,
        None,
    )?;
    crate::desk_log_info!(
        "library",
        "Setting updates_enabled={} for {} in steam_path='{}'",
        enabled,
        crate::core::logger::format_appid(app_id),
        steam_path
    );
    // Safety net before locking a game to a fixed version: realign the
    // informational pins to the manifests Steam ACTUALLY installed, so
    // "Disable updates" reactivates the CURRENT version's GIDs. Without this,
    // updates Steam applied while the synchronizer could not observe them
    // (Desk closed, checkpoint reset, cleaned depotcache) would resurrect a
    // stale pin and trigger a downgrade. Local-only and best-effort: a
    // failure here must not block the user's explicit toggle.
    if !enabled {
        match crate::core::hubcap_update_monitor::realign_pins_to_installed(
            &steam_path,
            app_id,
            &_mutation,
        ) {
            Ok(0) => {}
            Ok(realigned) => crate::desk_log_info!(
                "library",
                "Pre-lock pin realignment for {}: {} pin(s) moved to the installed manifests",
                crate::core::logger::format_appid(app_id),
                realigned
            ),
            Err(error) => crate::desk_log_warn!(
                "library",
                "Pre-lock pin realignment failed for {}: {} (continuing with the toggle)",
                crate::core::logger::format_appid(app_id),
                error
            ),
        }
    }
    let changed =
        match LuaManifestPins::new(steam_path.clone(), app_id).set_updates_enabled(enabled) {
            Ok(c) => c,
            Err(e) => {
                crate::desk_log_error!(
                    "library",
                    "Failed to set updates_enabled={} for {}: {}",
                    enabled,
                    crate::core::logger::format_appid(app_id),
                    e
                );
                return Err(e);
            }
        };
    crate::desk_log_info!(
        "library",
        "Updates {} for {}: {} manifest pin(s) modified",
        if enabled { "enabled" } else { "disabled" },
        crate::core::logger::format_appid(app_id),
        changed
    );
    // Every Lua change must land in AetherData: the toggle rewrote the pins
    // (comment/uncomment), so archive the resulting Lua version. Deduplicated
    // by content — repeated toggles never create duplicate copies. For the
    // disable direction the pre-lock realignment above already archived its
    // own pre/post states; this captures the final uncommented-pins version.
    if changed > 0 {
        if let (Ok(final_lua), Ok(backup)) = (
            LuaManifestPins::new(steam_path, app_id).read_lua(),
            crate::core::backup::GameBackup::for_app(app_id),
        ) {
            let _ = backup.store_history_version(app_id, final_lua.as_bytes());
        }
    }

    let message = if enabled {
        format!(
            "Updates enabled for App ID {}. {} manifest pin(s) disabled.",
            app_id, changed
        )
    } else {
        format!(
            "Updates disabled for App ID {}. {} manifest pin(s) restored.",
            app_id, changed
        )
    };
    crate::core::library_events::notify_lua_changed(
        &app,
        crate::core::library_events::LibraryChangeOrigin::LibraryAction,
        [app_id],
    );
    Ok(message)
}

#[tauri::command]
pub fn remove_lua_game_from_library(app: tauri::AppHandle, app_id: u32) -> Result<String, String> {
    let steam_path = command_steam_path(&app)?;
    let _mutation = crate::core::game_mutations::try_acquire(
        std::path::Path::new(&steam_path),
        app_id,
        "remove_lua_game_from_library",
    )?;
    crate::core::steam_process::ensure_game_not_running(
        std::path::Path::new(&steam_path),
        app_id,
        None,
    )?;
    crate::desk_log_info!(
        "library",
        "Removing Lua game {} from library (steam_path='{}')",
        crate::core::logger::format_appid(app_id),
        steam_path
    );

    // Archive through the game's backup tree so the deleted Lua stays
    // restorable. A backup failure must not block the removal: the file is
    // still deleted and the copy is best-effort.
    let backup = match crate::core::backup::GameBackup::for_app(app_id) {
        Ok(backup) => Some(backup),
        Err(error) => {
            crate::desk_log_warn!(
                "library",
                "No backup tree for {}; removing its Lua without an archive: {}",
                crate::core::logger::format_appid(app_id),
                error
            );
            None
        }
    };
    let report = crate::core::library_removal::remove_lua_from_library(
        &steam_path,
        app_id,
        backup.as_ref(),
    )?;

    if report.lua_removed {
        crate::desk_log_info!(
            "library",
            "Successfully removed Lua files for {} from stplug-in",
            crate::core::logger::format_appid(app_id)
        );
        crate::core::library_events::notify_lua_changed(
            &app,
            crate::core::library_events::LibraryChangeOrigin::LibraryAction,
            [app_id],
        );
        Ok(format!("App ID {} removed from Aether library.", app_id))
    } else {
        crate::desk_log_warn!(
            "library",
            "No Lua file found for {} in stplug-in",
            crate::core::logger::format_appid(app_id)
        );
        Ok(format!("No Lua file found for App ID {}.", app_id))
    }
}

#[tauri::command]
pub async fn apply_specific_version_edits(
    app: tauri::AppHandle,
    app_id: u32,
    edits: Vec<LuaManifestEdit>,
) -> Result<Vec<LuaManifestRow>, String> {
    use crate::application::acquisition::{global_registry, AcquisitionKind, AcquisitionPhase};

    let steam_path = command_steam_path(&app)?;
    {
        let root = std::path::PathBuf::from(&steam_path);
        tauri::async_runtime::spawn_blocking(move || {
            crate::core::steam_process::ensure_game_not_running(&root, app_id, None)
        })
        .await
        .map_err(|e| format!("Running-game check task failed: {e}"))??;
    }
    let mut job = global_registry().start(
        app_id,
        AcquisitionKind::VersionManual,
        None,
        "Starting version edits...",
        Some(app.clone()),
    )?;
    let cancel = job.cancel_token();
    crate::desk_log_info!(
        "library",
        "Applying {} specific version edit(s) for {} in steam_path='{}'",
        edits.len(),
        crate::core::logger::format_appid(app_id),
        steam_path
    );

    let result = async {
        job.transition(
            AcquisitionPhase::ResolvingSource,
            "Previewing Lua manifest edits...",
        )?;
        let pins_editor = LuaManifestPins::new(steam_path.clone(), app_id);
        let (next_lua, mut rows) = pins_editor.preview_edits(&edits)?;
        let pins: Vec<DepotManifestPin> =
            pins_from_rows(LuaManifestPins::rows_for_manifest_sync(&next_lua));

        // Local-first + public-mirror + Hubcap resolution.
        job.transition(
            AcquisitionPhase::CompletingManifests,
            "Resolving required manifests...",
        )?;
        let settings = load_settings(&app);
        let generation = if settings.hubcap_api_key.trim().is_empty() {
            crate::manifest::resolver::Generation::PublicMirrorOnly
        } else {
            crate::manifest::resolver::Generation::SettingsKey(settings.hubcap_api_key.clone())
        };
        let resolution = crate::manifest::resolver::resolve_cancellable(
            crate::manifest::resolver::ManifestRequest {
                steam_path: steam_path.clone(),
                app_id,
                pins: pins.clone(),
                generation,
            },
            Some(&cancel),
        )
        .await?;
        if !resolution.is_complete() {
            if settings.hubcap_api_key.trim().is_empty() {
                return Err(
                    "The selected version could not be resolved locally: check the build/version, or configure a Hubcap API key to generate the missing manifests.".to_string(),
                );
            }
            return Err(
                "The selected version could not be completed with the Hubcap key (generation failed or unsupported). Check the build/version.".to_string(),
            );
        }
        let mut generated = resolution.generated;

        // Best-effort preparation of currently mounted ACF manifests so Steam
        // can read the delta source from `depotcache` before hot-reloading the
        // new `.lua`. Local backup hits cost zero network/quota; missing source
        // manifests never block the version switch.
        let diff_pins =
            crate::manifest::resolver::collect_mounted_diff_pins(&steam_path, app_id, &pins);
        if !diff_pins.is_empty() {
            let diff_generation = if settings.hubcap_api_key.trim().is_empty() {
                crate::manifest::resolver::Generation::PublicMirrorOnly
            } else {
                crate::manifest::resolver::Generation::SettingsKey(settings.hubcap_api_key.clone())
            };
            match crate::manifest::resolver::resolve_cancellable(
                crate::manifest::resolver::ManifestRequest {
                    steam_path: steam_path.clone(),
                    app_id,
                    pins: diff_pins.clone(),
                    generation: diff_generation,
                },
                Some(&cancel),
            )
            .await
            {
                Ok(diff_res) => {
                    crate::desk_log_info!(
                        "manifest",
                        "Mounted ACF diff manifest prep app_id={} checked={} restored={} generated={} missing={}",
                        app_id,
                        diff_pins.len(),
                        diff_res.restored,
                        diff_res.generated.len(),
                        diff_res.missing.len()
                    );
                    if !diff_res.missing.is_empty() {
                        crate::desk_log_warn!(
                            "manifest",
                            "Mounted ACF diff manifest(s) still missing for app_id={}: {:?}",
                            app_id,
                            diff_res
                                .missing
                                .iter()
                                .map(|p| format!("{}_{}", p.depot_id, p.manifest_id))
                                .collect::<Vec<_>>()
                        );
                    }
                    generated.extend(diff_res.generated);
                }
                Err(err) => {
                    crate::desk_log_warn!(
                        "manifest",
                        "Mounted ACF diff manifest prep failed for app_id={} (continuing): {}",
                        app_id,
                        err
                    );
                }
            }
        }

        job.transition(
            AcquisitionPhase::PreparingCommit,
            "Preparing atomic Steam commit...",
        )?;
        let plan = crate::core::game_mutations::MutationPlan::prepare(
            std::path::Path::new(&steam_path),
            app_id,
            "specific-edits",
        )?;

        job.transition(
            AcquisitionPhase::Committing,
            "Installing manifests and Lua...",
        )?;
        let _mutation = plan.commit_for(&app).await?;

        // Publish the Lua and any newly generated exact manifests together. The
        // old Lua remains untouched if staging/generation fails.
        SteamCompat::new(&steam_path).install_lua_and_manifest_files(
            app_id,
            &next_lua,
            &generated,
        )?;

        let remaining = crate::manifest::resolver::verify_available(&steam_path, app_id, &pins);
        if !remaining.missing.is_empty() {
            return Err(format!(
                "Specific version was not committed safely: {} manifest(s) are still missing",
                remaining.missing.len()
            ));
        }

        job.transition(
            AcquisitionPhase::PostCommit,
            "Backing up Lua and manifests...",
        )?;
        if let Ok(backup) = crate::core::backup::GameBackup::for_app(app_id) {
            let depotcache = std::path::PathBuf::from(&steam_path).join("depotcache");
            let _ = backup.backup_lua_variant(app_id, &next_lua, &generated);
            let _ = backup.backup_referenced_manifests(&next_lua, &depotcache);
        }
        crate::core::library_events::notify_lua_changed(
            &app,
            crate::core::library_events::LibraryChangeOrigin::LibraryAction,
            [app_id],
        );
        crate::steam::appinfo::annotate_manifest_rows(
            std::path::Path::new(&steam_path),
            app_id,
            &mut rows,
        );
        crate::desk_log_info!(
            "library",
            "Successfully applied specific version edits for {}: {} row(s) active, {} manifest(s) generated",
            crate::core::logger::format_appid(app_id),
            rows.len(),
            generated.len()
        );
        Ok(rows)
    }
    .await;

    job.finish(result, "Manifest edits applied.")
}

#[cfg(test)]
mod batch_update_state_tests {
    use super::{read_update_states_for_apps, LuaGameUpdateStateEntry};

    #[test]
    fn batch_update_states_distinguishes_enabled_blocked_no_pins_and_missing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let plugin_dir = temp.path().join("config").join("stplug-in");
        std::fs::create_dir_all(&plugin_dir).expect("plugin dir");
        std::fs::write(
            plugin_dir.join("480.lua"),
            "addappid(480)\naddappid(481, 1, \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\")\n--setManifestid(481, \"123456\")\n",
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("730.lua"),
            "addappid(730)\naddappid(731, 1, \"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\")\nsetManifestid(731, \"654321\")\n",
        )
        .unwrap();
        std::fs::write(plugin_dir.join("570.lua"), "addappid(570)\n").unwrap();

        let states =
            read_update_states_for_apps(&temp.path().display().to_string(), &[480, 730, 570, 999]);
        assert_eq!(
            states,
            vec![
                LuaGameUpdateStateEntry {
                    app_id: 480,
                    updates_enabled: true,
                    has_pins: true,
                },
                LuaGameUpdateStateEntry {
                    app_id: 730,
                    updates_enabled: false,
                    has_pins: true,
                },
                LuaGameUpdateStateEntry {
                    app_id: 570,
                    updates_enabled: false,
                    has_pins: false,
                },
                LuaGameUpdateStateEntry {
                    app_id: 999,
                    updates_enabled: false,
                    has_pins: false,
                },
            ]
        );
    }
}
