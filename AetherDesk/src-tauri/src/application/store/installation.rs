//! Shared Steam publication pipeline for provider packages.
//!
//! Provider acquisition is deliberately absent from this module. Callers pass
//! a complete package; this module owns mutation locking, ordered publication,
//! completeness verification, update policy, backup and library notification.

use super::package_completion::enabled_pins_from_content;
use crate::core::backup::GameBackup;
use crate::core::game_mutations::MutationPlan;
use crate::core::settings::load_settings;
use crate::manifest::package::{ManifestPackage, ManifestPackageFile};
use crate::manifest::pins::{LuaManifestPins, LuaManifestRow};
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

/// Emits `notify_store_change` when dropped once armed, ensuring the UI
/// observes any committed Lua/manifest change even when a post-commit step
/// returns `Err`.
struct StoreChangeNotifier<'a> {
    app: &'a tauri::AppHandle,
    app_id: u32,
    armed: bool,
}

impl<'a> StoreChangeNotifier<'a> {
    fn armed(app: &'a tauri::AppHandle, app_id: u32) -> Self {
        Self {
            app,
            app_id,
            armed: true,
        }
    }

    fn fire_now(mut self) {
        if self.armed {
            self.armed = false;
            notify_store_change(self.app, self.app_id);
        }
    }
}

impl Drop for StoreChangeNotifier<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.armed = false;
            notify_store_change(self.app, self.app_id);
        }
    }
}

pub(super) async fn install_standard_package(
    app: &tauri::AppHandle,
    app_id: u32,
    steam_path: &str,
    package: ManifestPackage,
    source: &str,
    plan: MutationPlan,
) -> Result<String, String> {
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
    steam.install_lua_and_manifest_files(app_id, &package.lua_content, &package.manifest_files)?;
    let notifier = StoreChangeNotifier::armed(app, app_id);
    verify_referenced_manifests(app_id, steam_path, &package.lua_content)?;
    apply_update_policy_and_backup(
        app,
        app_id,
        steam_path,
        &package.lua_content,
        &package.manifest_files,
    )?;

    // The refresh acquires its own mutation plan; never nest per-game locks.
    drop(mutation);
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
    notifier.fire_now();
    Ok(format!(
        "Successfully completed {} download for App ID {}. Lua installed, {} manifest file(s) preloaded into Steam depotcache.",
        source,
        app_id,
        package.manifest_files.len()
    ))
}

pub(super) async fn install_specific_package(
    app: &tauri::AppHandle,
    app_id: u32,
    steam_path: &str,
    package: ManifestPackage,
    source: &str,
    plan: MutationPlan,
    policy: SpecificInstallPolicy,
) -> Result<Vec<LuaManifestRow>, String> {
    let manifest_rows = LuaManifestPins::rows_from_content(&package.lua_content);
    if manifest_rows.is_empty() {
        return Err(format!(
            "The downloaded Lua from {} does not contain any setManifestid entries, so it was not installed.",
            source
        ));
    }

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
    steam.install_lua_and_manifest_files(app_id, &package.lua_content, &package.manifest_files)?;
    let notifier = StoreChangeNotifier::armed(app, app_id);
    verify_referenced_manifests(app_id, steam_path, &package.lua_content)?;
    apply_update_policy_and_backup(
        app,
        app_id,
        steam_path,
        &package.lua_content,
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
    notifier.fire_now();
    Ok(installed_rows)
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

fn verify_referenced_manifests(
    app_id: u32,
    steam_path: &str,
    lua_content: &str,
) -> Result<(), String> {
    let pins = enabled_pins_from_content(lua_content);
    let completeness = resolver::verify_available(steam_path, app_id, &pins);
    if !completeness.missing.is_empty() {
        let missing = completeness
            .missing
            .iter()
            .map(|pin| format!("{}_{}", pin.depot_id, pin.manifest_id))
            .collect::<Vec<_>>()
            .join(", ");
        crate::desk_log_error!(
            "store",
            "Manifest completion gate failed app_id={} missing={}",
            app_id,
            completeness.missing.len()
        );
        return Err(format!(
            "Package was not completed: {} referenced manifest(s) are missing or empty after install: {}",
            completeness.missing.len(),
            missing
        ));
    }
    crate::desk_log_info!(
        "store",
        "Manifest completion gate passed app_id={} verified={}",
        app_id,
        completeness.verified
    );
    Ok(())
}

fn apply_update_policy_and_backup(
    app: &tauri::AppHandle,
    app_id: u32,
    steam_path: &str,
    lua_fallback: &str,
    manifests: &[ManifestPackageFile],
) -> Result<(), String> {
    let settings = load_settings(app);
    crate::desk_log_debug!(
        "store",
        "Update policy after package install app_id={} enabled={}",
        app_id,
        settings.download_games_with_updates_on
    );
    let backup = GameBackup::for_app(app_id)?;
    apply_update_policy_and_backup_with(
        &backup,
        settings.download_games_with_updates_on,
        app_id,
        steam_path,
        lua_fallback,
        manifests,
    )
}

/// The install-time policy and backup with the update flag injected, so the
/// ordering can be exercised without a Tauri handle: the installed Lua is
/// read before the policy rewrites the pins and again after it.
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
}
