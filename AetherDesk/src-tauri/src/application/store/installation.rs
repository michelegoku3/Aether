//! Shared Steam publication pipeline for provider packages.
//!
//! Provider acquisition is deliberately absent from this module. Callers pass
//! a complete package; this module owns mutation locking, ordered publication,
//! completeness verification, update policy, backup and library notification.

use super::package_completion::enabled_pins_from_content;
use crate::application::acquisition::{AcquisitionJob, AcquisitionPhase};
use crate::core::backup::GameBackup;
use crate::core::game_mutations::MutationPlan;
use crate::core::settings::load_settings;
use crate::manifest::package::{ManifestPackage, ManifestPackageFile};
use crate::manifest::pins::{DepotManifestPin, LuaManifestPins, LuaManifestRow};
use crate::manifest::resolver;
use crate::steam::compat::SteamCompat;

#[derive(Debug, Clone, Copy)]
pub(super) struct SpecificInstallPolicy {
    /// When false, partial Steam downloads are left in place (Hubcap behavior);
    /// when true, they are cleared before publication (Ryuu and LuaTools).
    pub clear_residual_download: bool,
}

impl Default for SpecificInstallPolicy {
    fn default() -> Self {
        Self {
            clear_residual_download: true,
        }
    }
}

pub(super) async fn install_standard_package(
    app: &tauri::AppHandle,
    app_id: u32,
    steam_path: &str,
    package: ManifestPackage,
    source: &str,
    job: &mut AcquisitionJob,
) -> Result<String, String> {
    job.transition(
        AcquisitionPhase::PreparingCommit,
        "Preparing atomic Steam commit...",
    )?;
    let updates_on = load_settings(app).download_games_with_updates_on;
    let published_lua = prepare_published_lua(&package.lua_content, updates_on)?;
    // Prepare the mutation plan after network acquisition completes so long
    // downloads never race against background monitors or Steam ACF writes.
    let plan = MutationPlan::prepare(
        std::path::Path::new(steam_path),
        app_id,
        "install_standard_package",
    )?;

    job.transition(
        AcquisitionPhase::Committing,
        "Installing manifests and Lua...",
    )?;
    let mutation = plan.commit_for(app).await?;
    let steam = SteamCompat::new(steam_path);
    steam.clear_residual_download_state(app_id);
    // Contract §3 (manifest first, Lua last): publish any locally backed-up
    // manifests into depotcache and verify completeness BEFORE committing the
    // Lua hot-reload trigger.
    restore_local_manifests(app_id, steam_path, &package.lua_content).await?;
    verify_package_completeness_before_commit(
        app_id,
        steam_path,
        &package.lua_content,
        &package.manifest_files,
    )?;
    // Single atomic publish: update policy was already applied in memory so
    // AetherDLL observes one clean Lua write instead of a double hot-reload.
    steam.install_lua_and_manifest_files(app_id, &published_lua, &package.manifest_files)?;

    job.transition(
        AcquisitionPhase::PostCommit,
        "Backing up Lua and manifests...",
    )?;
    let post = GameBackup::for_app(app_id).and_then(|backup| {
        backup.backup_installed_lua(
            app_id,
            &package.lua_content,
            &published_lua,
            &package.manifest_files,
        )
    });
    // The refresh acquires its own mutation plan; never nest per-game locks.
    drop(mutation);
    if let Err(error) = post {
        notify_store_change(app, app_id);
        return Err(error);
    }
    match crate::manifest::pin_refresh::refresh_game_pins_from_hubcap(app.clone(), app_id).await {
        Ok(report) if report.staged > 0 || report.realigned > 0 => crate::desk_log_info!(
            "store",
            "Post-install pin refresh app_id={} staged={} realigned={}",
            app_id,
            report.staged,
            report.realigned
        ),
        Ok(_) => {}
        Err(error) => crate::desk_log_warn!(
            "store",
            "Post-install pin refresh not applied app_id={}: {}",
            app_id,
            error
        ),
    }
    notify_store_change(app, app_id);
    Ok(format!(
        "Successfully completed {source} download for App ID {app_id}."
    ))
}

/// Headless equivalent of [`install_standard_package`] for `--sidecar-add`.
/// Uses the same atomic publish order (Contract §3: manifests first, Lua last),
/// optimistic mutation verification, and backup pipeline without requiring a
/// live Tauri window handle.
pub(super) async fn install_standard_package_headless(
    updates_on: bool,
    app_id: u32,
    steam_path: &str,
    package: ManifestPackage,
    source: &str,
    job: &mut AcquisitionJob,
) -> Result<String, String> {
    job.transition(
        AcquisitionPhase::PreparingCommit,
        "Preparing atomic Steam commit...",
    )?;
    let published_lua = prepare_published_lua(&package.lua_content, updates_on)?;
    let plan = MutationPlan::prepare(
        std::path::Path::new(steam_path),
        app_id,
        "install_standard_package_headless",
    )?;

    job.transition(
        AcquisitionPhase::Committing,
        "Installing manifests and Lua...",
    )?;
    let mutation = plan.commit().await?;
    let steam = SteamCompat::new(steam_path);
    steam.clear_residual_download_state(app_id);
    restore_local_manifests(app_id, steam_path, &package.lua_content).await?;
    verify_package_completeness_before_commit(
        app_id,
        steam_path,
        &package.lua_content,
        &package.manifest_files,
    )?;
    steam.install_lua_and_manifest_files(app_id, &published_lua, &package.manifest_files)?;

    job.transition(
        AcquisitionPhase::PostCommit,
        "Backing up Lua and manifests...",
    )?;
    let post = GameBackup::for_app(app_id).and_then(|backup| {
        backup.backup_installed_lua(
            app_id,
            &package.lua_content,
            &published_lua,
            &package.manifest_files,
        )
    });
    drop(mutation);
    post?;
    Ok(format!(
        "Successfully completed {source} download for App ID {app_id}."
    ))
}

pub(super) async fn install_specific_package(
    app: &tauri::AppHandle,
    app_id: u32,
    steam_path: &str,
    package: ManifestPackage,
    source: &str,
    policy: SpecificInstallPolicy,
    job: &mut AcquisitionJob,
) -> Result<Vec<LuaManifestRow>, String> {
    let manifest_rows = LuaManifestPins::rows_from_content(&package.lua_content);
    if manifest_rows.is_empty() {
        return Err(format!(
            "The downloaded Lua from {} does not contain any setManifestid entries, so it was not installed.",
            source
        ));
    }

    job.transition(
        AcquisitionPhase::PreparingCommit,
        "Preparing atomic Steam commit...",
    )?;
    let updates_on = load_settings(app).download_games_with_updates_on;
    let published_lua = prepare_published_lua(&package.lua_content, updates_on)?;
    let plan = MutationPlan::prepare(
        std::path::Path::new(steam_path),
        app_id,
        "install_specific_package",
    )?;

    job.transition(
        AcquisitionPhase::Committing,
        "Installing manifests and Lua...",
    )?;
    let _mutation = plan.commit_for(app).await?;
    let steam = SteamCompat::new(steam_path);
    if policy.clear_residual_download {
        steam.clear_residual_download_state(app_id);
    }
    // Contract §3 (manifest first, Lua last): restore backup manifests and
    // verify completeness BEFORE committing the Lua trigger.
    restore_local_manifests(app_id, steam_path, &package.lua_content).await?;
    verify_package_completeness_before_commit(
        app_id,
        steam_path,
        &package.lua_content,
        &package.manifest_files,
    )?;
    steam.install_lua_and_manifest_files(app_id, &published_lua, &package.manifest_files)?;

    job.transition(
        AcquisitionPhase::PostCommit,
        "Backing up and verifying Lua...",
    )?;
    let result = (|| -> Result<Vec<LuaManifestRow>, String> {
        let backup = GameBackup::for_app(app_id)?;
        backup.backup_installed_lua(
            app_id,
            &package.lua_content,
            &published_lua,
            &package.manifest_files,
        )?;

        let mut installed_rows =
            LuaManifestPins::new(steam_path.to_string(), app_id).rows_from_file()?;
        if installed_rows.len() != manifest_rows.len() {
            return Err(format!(
                "Lua install verification failed: downloaded file had {} setManifestid entries, installed file has {}.",
                manifest_rows.len(),
                installed_rows.len()
            ));
        }
        crate::steam::appinfo::annotate_manifest_rows(
            std::path::Path::new(steam_path),
            app_id,
            &mut installed_rows,
        );
        Ok(installed_rows)
    })();
    notify_store_change(app, app_id);
    result
}

/// Returns enabled pins in `lua_content` that are neither bundled in
/// `bundled` nor already available in Steam's local `depotcache`.
pub(crate) fn missing_pins_for_package(
    steam_path: &str,
    app_id: u32,
    lua_content: &str,
    bundled: &[ManifestPackageFile],
) -> Vec<DepotManifestPin> {
    let pins = enabled_pins_from_content(lua_content);
    if pins.is_empty() {
        return Vec::new();
    }
    let bundled_names: std::collections::HashSet<String> = bundled
        .iter()
        .filter(|file| !file.bytes.is_empty())
        .filter_map(|file| {
            std::path::Path::new(&file.file_name)
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.to_ascii_lowercase())
        })
        .collect();
    let not_bundled: Vec<DepotManifestPin> = pins
        .into_iter()
        .filter(|pin| {
            !bundled_names.contains(&resolver::manifest_file_name(pin).to_ascii_lowercase())
        })
        .collect();
    if not_bundled.is_empty() {
        return Vec::new();
    }
    resolver::verify_available(steam_path, app_id, &not_bundled).missing
}

/// Installs a fix-paired manifest package with updates force-locked
/// (`updates_on = false`), honoring Contract §3 (manifests before Lua),
/// per-game mutation locking, backup, and library notification without
/// running post-install Hubcap pin realignment.
pub(crate) async fn install_locked_fix_manifest(
    app: &tauri::AppHandle,
    app_id: u32,
    steam_path: &str,
    package: ManifestPackage,
    source_label: &str,
) -> Result<String, String> {
    let published_lua = prepare_published_lua(&package.lua_content, false)?;
    let plan = MutationPlan::prepare(
        std::path::Path::new(steam_path),
        app_id,
        "install_locked_fix_manifest",
    )?;
    let mutation = plan.commit_for(app).await?;
    let steam = SteamCompat::new(steam_path);
    steam.clear_residual_download_state(app_id);
    restore_local_manifests(app_id, steam_path, &package.lua_content).await?;
    verify_package_completeness_before_commit(
        app_id,
        steam_path,
        &package.lua_content,
        &package.manifest_files,
    )?;
    steam.install_lua_and_manifest_files(app_id, &published_lua, &package.manifest_files)?;

    let post = GameBackup::for_app(app_id).and_then(|backup| {
        backup.backup_installed_lua(
            app_id,
            &package.lua_content,
            &published_lua,
            &package.manifest_files,
        )
    });
    drop(mutation);
    notify_store_change(app, app_id);
    post?;
    crate::desk_log_info!(
        "luatools_fixes",
        "Installed locked fix manifest for {} ({} manifest file(s), source='{}')",
        crate::core::logger::format_appid(app_id),
        package.manifest_files.len(),
        source_label
    );
    Ok(format!(
        "Installed {source_label} manifest for App ID {app_id} (updates locked)."
    ))
}

/// Applies the install-time update policy in memory before publishing so the
/// disk commit writes `<app_id>.lua` once instead of triggering a double
/// hot-reload in AetherDLL.
pub(crate) fn prepare_published_lua(pristine: &str, updates_on: bool) -> Result<String, String> {
    if !updates_on {
        return Ok(pristine.to_string());
    }
    let (next, _) = LuaManifestPins::preview_updates_enabled(pristine, true)?;
    Ok(next.unwrap_or_else(|| pristine.to_string()))
}

async fn restore_local_manifests(
    app_id: u32,
    steam_path: &str,
    lua_content: &str,
) -> Result<(), String> {
    resolver::resolve(resolver::ManifestRequest {
        steam_path: steam_path.to_string(),
        app_id,
        pins: enabled_pins_from_content(lua_content),
        generation: resolver::Generation::LocalOnly,
    })
    .await?;
    Ok(())
}

/// Pre-commit completeness gate (§3): verifies every enabled pin in
/// `lua_content` is either bundled (non-empty) in `manifest_files` or already
/// available locally on disk, so a package with missing manifests is rejected
/// BEFORE `install_lua_and_manifest_files` publishes `<app_id>.lua`.
fn verify_package_completeness_before_commit(
    app_id: u32,
    steam_path: &str,
    lua_content: &str,
    manifest_files: &[ManifestPackageFile],
) -> Result<(), String> {
    let pins = enabled_pins_from_content(lua_content);
    if pins.is_empty() {
        return Ok(());
    }
    let bundled: std::collections::HashSet<String> = manifest_files
        .iter()
        .filter(|file| !file.bytes.is_empty())
        .filter_map(|file| {
            std::path::Path::new(&file.file_name)
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.to_ascii_lowercase())
        })
        .collect();
    let not_bundled: Vec<_> = pins
        .into_iter()
        .filter(|pin| !bundled.contains(&resolver::manifest_file_name(pin).to_ascii_lowercase()))
        .collect();
    if not_bundled.is_empty() {
        return Ok(());
    }
    let completeness = resolver::verify_available(steam_path, app_id, &not_bundled);
    if !completeness.missing.is_empty() {
        let missing = completeness
            .missing
            .iter()
            .map(|pin| format!("{}_{}", pin.depot_id, pin.manifest_id))
            .collect::<Vec<_>>()
            .join(", ");
        crate::desk_log_error!(
            "store",
            "Pre-commit manifest completeness gate failed app_id={} missing={}",
            app_id,
            completeness.missing.len()
        );
        return Err(format!(
            "Package was not installed: {} referenced manifest(s) are missing or empty before Lua commit: {}",
            completeness.missing.len(),
            missing
        ));
    }
    crate::desk_log_debug!(
        "store",
        "Pre-commit manifest completeness gate passed app_id={} bundled={} local={}",
        app_id,
        bundled.len(),
        completeness.verified
    );
    Ok(())
}

/// The install-time policy and backup with the update flag injected, kept for
/// backup characterization tests.
#[cfg(test)]
pub(crate) fn apply_update_policy_and_backup_with(
    backup: &GameBackup,
    updates_on: bool,
    app_id: u32,
    steam_path: &str,
    lua_fallback: &str,
    manifests: &[ManifestPackageFile],
) -> Result<(), String> {
    // The pristine content is the one the install published: read it before
    // the policy rewrites the pins.
    let before = SteamCompat::new(steam_path)
        .read_lua_config(app_id)
        .unwrap_or_else(|_| lua_fallback.to_string());
    if updates_on {
        LuaManifestPins::new(steam_path.to_string(), app_id)
            .set_updates_enabled(true)
            .map(|_| ())?;
    }
    let after = SteamCompat::new(steam_path)
        .read_lua_config(app_id)
        .unwrap_or_else(|_| lua_fallback.to_string());
    backup.backup_installed_lua(app_id, &before, &after, manifests)
}

fn notify_store_change(app: &tauri::AppHandle, app_id: u32) {
    crate::core::library_events::notify_lua_changed(
        app,
        crate::core::library_events::LibraryChangeOrigin::Store,
        [app_id],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_commit_completeness_gate_rejects_missing_pin_and_accepts_bundled_or_local() {
        let steam = tempfile::tempdir().expect("temp steam dir");
        std::fs::write(steam.path().join("steam.exe"), b"fake-steam").expect("steam.exe");
        std::fs::create_dir_all(steam.path().join("depotcache")).expect("depotcache");
        let steam_path = steam.path().display().to_string();

        let lua = "addappid(100)\nsetManifestid(101, \"1001\")\nsetManifestid(102, \"2002\")\n";
        let bundled = vec![ManifestPackageFile {
            file_name: "101_1001.manifest".to_string(),
            bytes: b"bundled-101".to_vec(),
        }];

        // Pin 102:2002 is neither bundled nor on disk -> must fail BEFORE Lua commit.
        let err =
            verify_package_completeness_before_commit(987_654_321, &steam_path, lua, &bundled)
                .expect_err("missing non-bundled pin must fail before Lua commit");
        assert!(
            err.contains("102_2002"),
            "error must name missing pin: {err}"
        );

        // Once 102_2002.manifest is present in depotcache, pre-commit gate passes.
        std::fs::write(
            steam.path().join("depotcache").join("102_2002.manifest"),
            b"local-102",
        )
        .expect("write local manifest");
        verify_package_completeness_before_commit(987_654_321, &steam_path, lua, &bundled)
            .expect("bundled + local manifests satisfy pre-commit gate");
    }

    #[test]
    fn prepare_published_lua_applies_update_policy_in_memory() {
        let pristine = "addappid(100)\nsetManifestid(101, \"1001\")\n";
        assert_eq!(prepare_published_lua(pristine, false).unwrap(), pristine);
        let commented = prepare_published_lua(pristine, true).unwrap();
        assert!(commented.contains("--setManifestid(101, \"1001\")"));
    }

    #[test]
    fn missing_pins_for_package_excludes_bundled_and_local_manifests() {
        let steam = tempfile::tempdir().expect("temp steam dir");
        std::fs::write(steam.path().join("steam.exe"), b"fake-steam").expect("steam.exe");
        std::fs::create_dir_all(steam.path().join("depotcache")).expect("depotcache");
        std::fs::write(
            steam.path().join("depotcache").join("102_2002.manifest"),
            b"local-102",
        )
        .expect("write local");
        let steam_path = steam.path().display().to_string();

        let lua = "addappid(100)\nsetManifestid(101, \"1001\")\nsetManifestid(102, \"2002\")\nsetManifestid(103, \"3003\")\n";
        let bundled = vec![ManifestPackageFile {
            file_name: "101_1001.manifest".to_string(),
            bytes: b"bundled-101".to_vec(),
        }];

        let missing = missing_pins_for_package(&steam_path, 987_654_322, lua, &bundled);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].depot_id, 103);
        assert_eq!(missing[0].manifest_id, "3003");
    }
}
