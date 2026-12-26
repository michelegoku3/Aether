//! Transactional UCOnline2 deploy onto a game.
//!
//! Every deploy phase is idempotent and records its inverse action in a
//! JOURNAL (`<backup>/<app_id>/uc_online2/journal.json`): `disable()`
//! replays the journal in reverse order and restores the original tree
//! byte-for-byte.
//!
//! Phases:
//!   0. pre-flight (bundle, arch, writable directories)
//!   1. original backups (Steamworks dll, ini, plugins/) → backup dir
//!   2. conflict quarantine (moved to backup/)
//!   3. UCOnline2 DLL copy (per architecture; also on refresh/upgrade)
//!   4. early overlay proxy (version.dll / XINPUT1_3.dll)
//!   5. union-crax.ini write (atomic)
//!   6. deploy of plugins required by detected backends
//!   7. state record persistence

use crate::core::state_io::copy_atomic;
use crate::core::state_io::write_atomic;
use crate::external_tools::fs::move_path;
use crate::online::bundle::Uco2Bundle;
use crate::online::config::{build_ini, harvest_dlc};
use crate::online::detect::overlay_target;
use crate::online::revert;
use crate::online::state::{now_epoch_secs, OnlineStateStore};
use crate::online::types::{Conflict, DetectionReport, OnlineEnableRequest, OnlineRecord};
use std::fs;
use std::path::{Path, PathBuf};

const UCO2_BACKUP_SUBDIR: &str = "uc_online2";
const JOURNAL_FILE: &str = "journal.json";
const ORIGINAL_SUBDIR: &str = "original";

/// Backup dir of a game: `<backup_root>/<app_id>/uc_online2/`.
pub fn backup_dir_for(backup_root: &Path, app_id: u32) -> PathBuf {
    backup_root
        .join(app_id.to_string())
        .join(UCO2_BACKUP_SUBDIR)
}

/// Journaled action (serialized into `journal.json`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum JournalEntry {
    /// Game file moved to the backup dir. `original` = where it was,
    /// `backup` = where it is now (restore it on disable).
    BackedUp { original: PathBuf, backup: PathBuf },
    /// UCO2 file copied into the game (must be REMOVED on disable).
    Deployed { path: PathBuf },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Journal {
    pub entries: Vec<JournalEntry>,
}

impl Journal {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(JOURNAL_FILE);
        std::fs::read_to_string(path)
            .ok()
            .and_then(|content| serde_json::from_str(&content).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(&dir.join(JOURNAL_FILE), json.as_bytes())
    }
}

/// Run the full deploy. Idempotent: the first enable journals
/// backup/quarantine; later refreshes recopy DLL/plugin/overlay from the
/// current bundle (version upgrade) and rewrite the ini.
pub fn deploy(
    app_id: u32,
    detection: &DetectionReport,
    bundle: &Uco2Bundle,
    request: &OnlineEnableRequest,
    backup_root: &Path,
    state_path: &Path,
) -> Result<OnlineRecord, String> {
    let backup_dir = backup_dir_for(backup_root, app_id);

    // ---- Phase 0: pre-flight & Aether-managed policy ----
    let (normalized_request, overridden_flags) = request.with_aether_managed_locks();
    if !overridden_flags.is_empty() {
        crate::desk_log_info!(
            "online",
            "sm=uco2_policy app={} overridden={:?}",
            app_id,
            overridden_flags
        );
    }
    let request = &normalized_request;

    if request.deploy_photon
        && detection.backends.has_photon_bolt()
        && !request.photon.keep_game_app
    {
        return Err(
            "Photon Bolt detected: enable KeepGameApp because Bolt AppId replacement is unsupported."
                .to_string(),
        );
    }
    let steam_api_dir = detection
        .steam_api_dir
        .as_deref()
        .ok_or_else(|| "Detection found no place for steam_api(64).dll.".to_string())?;
    let ini_dir = &detection.ini_dir;
    let steam_api_path = steam_api_dir.join(detection.arch.steam_api_file_name());
    let steam_api_paths: Vec<PathBuf> = if detection.steam_api_paths.is_empty() {
        vec![steam_api_path.clone()]
    } else {
        detection.steam_api_paths.clone()
    };
    let x86_bundle_dll = bundle.steam_api_dll(crate::online::types::GameArch::X86);
    let x86_steam_api_paths: Vec<PathBuf> = if detection.x86_steam_api_paths.is_empty() {
        Vec::new()
    } else if x86_bundle_dll.is_file() {
        detection.x86_steam_api_paths.clone()
    } else {
        crate::desk_log_warn!(
            "online",
            "sm=uco2_deploy app={} phase=preflight x86_copies_skipped={} reason=missing_x86_bundle_dll",
            app_id,
            detection.x86_steam_api_paths.len()
        );
        Vec::new()
    };
    let ini_path = ini_dir.join("union-crax.ini");
    let plugins_dir = ini_dir.join("plugins");

    let mut store = OnlineStateStore::load(state_path);
    let previous_record = store.get(app_id).cloned();
    let already_enabled = previous_record.is_some();
    let previous_proxy = previous_record
        .as_ref()
        .and_then(|record| record.overlay_proxy_path.clone());

    fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(backup_dir.join(ORIGINAL_SUBDIR)).map_err(|e| e.to_string())?;
    let mut journal = Journal::load(&backup_dir);

    // Preexisting manual UCO2 files on disk (before Aether ever tracked this
    // game) are NOT game originals: backing them up would restore them on
    // Disable. Once `already_enabled` is true, Aether owns the journal and any
    // untracked steam_api copy (e.g. discovered on upgrade to multi-copy) MUST
    // still be backed up before being overwritten.
    let preexisting_uco2 = !already_enabled && ini_path.is_file();
    let mode = if already_enabled {
        "refresh"
    } else if preexisting_uco2 {
        "preexisting_uco2"
    } else {
        "fresh"
    };
    crate::desk_log_info!(
        "online",
        "sm=uco2_deploy app={} phase=start mode={} bundle={:?} prev_bundle={:?} arch={:?} steam_api_copies={} x86_extra_copies={} conflicts={} overlay_requested={}",
        app_id,
        mode,
        bundle.version(),
        previous_record.as_ref().and_then(|r| r.bundle_version.as_deref()),
        detection.arch,
        steam_api_paths.len(),
        x86_steam_api_paths.len(),
        detection.conflicts.len(),
        request.deploy_overlay_proxy
    );

    // The phases run in a closure so a failure can be rolled back with the
    // journal still in memory: a journal save that fails must not strand a
    // moved original behind a journal that never recorded the move.
    let outcome = (|| -> Result<OnlineRecord, String> {
        if !already_enabled {
            // ---- Phase 1: original backups ----
            for dll_path in &steam_api_paths {
                if dll_path.is_file() && !preexisting_uco2 {
                    let target = unique_backup_path(&backup_dir, "steam_api");
                    move_path(dll_path, &target)?;
                    journal.entries.push(JournalEntry::BackedUp {
                        original: dll_path.clone(),
                        backup: target,
                    });
                    // Persist each move: a cross-volume fallback is not atomic, so a
                    // crash must leave a journal entry that Disable can reconcile.
                    journal.save(&backup_dir)?;
                }
            }
            for dll_path in &x86_steam_api_paths {
                if dll_path.is_file() && !preexisting_uco2 {
                    let target = unique_backup_path(&backup_dir, "steam_api_x86");
                    move_path(dll_path, &target)?;
                    journal.entries.push(JournalEntry::BackedUp {
                        original: dll_path.clone(),
                        backup: target,
                    });
                    journal.save(&backup_dir)?;
                }
            }
            if ini_path.is_file() {
                // Already UCO2: keep a forensic copy outside the game tree
                // (never journaled as an original so Disable does not restore it)
                // before replacing it with AetherDesk's generated ini.
                let archived = unique_backup_path(&backup_dir, "preexisting_union-crax.ini");
                match fs::copy(&ini_path, &archived) {
                    Ok(_) => crate::desk_log_debug!(
                        "online",
                        "Archived preexisting union-crax.ini for app {} to {}",
                        app_id,
                        archived.display()
                    ),
                    Err(error) => crate::desk_log_warn!(
                        "online",
                        "Could not archive preexisting union-crax.ini for app {}: {}",
                        app_id,
                        error
                    ),
                }
                let _ = fs::remove_file(&ini_path);
            }
            if plugins_dir.is_dir() && !preexisting_uco2 {
                let target = unique_backup_path(&backup_dir, "plugins");
                move_path(&plugins_dir, &target)?;
                journal.entries.push(JournalEntry::BackedUp {
                    original: plugins_dir.clone(),
                    backup: target,
                });
                journal.save(&backup_dir)?;
            }

            // ---- Phase 2: conflict quarantine (outside the game tree) ----
            for conflict in &detection.conflicts {
                let path = conflict_path(conflict);
                if !path.is_file() {
                    continue;
                }
                let backup_name = format!(
                    "conflict_{}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
                );
                let target = unique_backup_path(&backup_dir, &backup_name);
                move_path(&path, &target)?;
                journal.entries.push(JournalEntry::BackedUp {
                    original: path,
                    backup: target,
                });
                journal.save(&backup_dir)?;
            }
            journal.save(&backup_dir)?;
        } else {
            // Refresh / upgrade: back up any newly discovered or moved steam_api
            // copy that is not yet tracked in the journal before overwriting it.
            for dll_path in &steam_api_paths {
                if !is_tracked_in_journal(&journal, dll_path) && dll_path.is_file() {
                    let target = unique_backup_path(&backup_dir, "steam_api");
                    move_path(dll_path, &target)?;
                    journal.entries.push(JournalEntry::BackedUp {
                        original: dll_path.clone(),
                        backup: target.clone(),
                    });
                    journal.save(&backup_dir)?;
                    crate::desk_log_debug!(
                        "online",
                        "Backed up unbacked original {} for app {} to {} (refresh/upgrade)",
                        dll_path.display(),
                        app_id,
                        target.display()
                    );
                }
            }
            for dll_path in &x86_steam_api_paths {
                if !is_tracked_in_journal(&journal, dll_path) && dll_path.is_file() {
                    let target = unique_backup_path(&backup_dir, "steam_api_x86");
                    move_path(dll_path, &target)?;
                    journal.entries.push(JournalEntry::BackedUp {
                        original: dll_path.clone(),
                        backup: target.clone(),
                    });
                    journal.save(&backup_dir)?;
                    crate::desk_log_debug!(
                        "online",
                        "Backed up unbacked x86 original {} for app {} to {} (refresh/upgrade)",
                        dll_path.display(),
                        app_id,
                        target.display()
                    );
                }
            }
        }

        // ---- Phase 3: UCOnline2 DLL copy (every copy; also on refresh: bundle bump) ----
        let bundle_dll = bundle.steam_api_dll(detection.arch);
        for dll_path in &steam_api_paths {
            if let Some(parent) = dll_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            copy_atomic(&bundle_dll, dll_path).map_err(|e| {
                format!(
                    "Failed to copy {} -> {}: {}",
                    bundle_dll.display(),
                    dll_path.display(),
                    e
                )
            })?;
            journal_deployed(&mut journal, dll_path);
            journal.save(&backup_dir)?;
            crate::desk_log_debug!(
                "online",
                "sm=uco2_deploy app={} phase=steam_api copied={}",
                app_id,
                dll_path.display()
            );
        }
        for dll_path in &x86_steam_api_paths {
            if let Some(parent) = dll_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            copy_atomic(&x86_bundle_dll, dll_path).map_err(|e| {
                format!(
                    "Failed to copy {} -> {}: {}",
                    x86_bundle_dll.display(),
                    dll_path.display(),
                    e
                )
            })?;
            journal_deployed(&mut journal, dll_path);
            journal.save(&backup_dir)?;
            crate::desk_log_debug!(
                "online",
                "sm=uco2_deploy app={} phase=steam_api_x86 copied={}",
                app_id,
                dll_path.display()
            );
        }

        // ---- Phase 4: early overlay proxy (retiring any legacy proxy path) ----
        let overlay_proxy_path = deploy_overlay_proxy(
            detection,
            bundle,
            request,
            previous_proxy.as_deref(),
            &backup_dir,
            &mut journal,
        )?;
        journal.save(&backup_dir)?;

        // ---- Phase 5: ini (always, even for refresh) ----
        let dlc_entries = harvest_dlc(&detection.game_root, ini_dir);
        let ini_content = build_ini(detection, request, &dlc_entries);
        write_atomic(&ini_path, ini_content.as_bytes())?;
        journal_deployed(&mut journal, &ini_path);
        journal.save(&backup_dir)?;
        crate::desk_log_info!(
            "online",
            "sm=uco2_deploy app={} phase=ini path={} local_saves={} force_ownership={} passthrough_ticket={} emulate_ticket={} sdr={} load_overlay={} get_stubbed_lol={} real_friend_game={} dlc_harvested={} load_dlls_early={:?} require_steam={} eos_keep_app={} photon_keep_app={} playfab_keep_title={}",
            app_id,
            ini_path.display(),
            request.local_saves,
            request.force_ownership,
            request.passthrough_ticket,
            request.emulate_ticket,
            request.sdr,
            request.load_overlay,
            request.get_stubbed_lol,
            request.real_friend_game,
            dlc_entries.len(),
            request.load_dlls_early,
            request.require_steam,
            request.eos.keep_game_app,
            request.photon.keep_game_app,
            request.playfab.keep_game_title
        );

        // ---- Phase 6: plugin ----
        let mut backends_deployed = Vec::new();
        for plugin in required_plugins(detection, request) {
            if let Some(source) = bundle.plugin_dll(plugin) {
                fs::create_dir_all(&plugins_dir).map_err(|e| e.to_string())?;
                let dest = plugins_dir.join(format!("{plugin}.dll"));
                copy_atomic(&source, &dest)?;
                backends_deployed.push(plugin.to_string());
                journal_deployed(&mut journal, &dest);
            }
        }
        if backends_deployed.is_empty() && already_enabled {
            backends_deployed = list_plugins_in(&plugins_dir);
        }
        journal.save(&backup_dir)?;
        crate::desk_log_info!(
            "online",
            "sm=uco2_deploy app={} phase=plugins deployed={:?}",
            app_id,
            backends_deployed
        );

        // ---- Phase 7: record ----
        let record = OnlineRecord {
            app_id,
            enabled_at: now_epoch_secs(),
            bundle_version: bundle.version(),
            og_app_id: request.og_app_id,
            spoof_app_id: request.spoof_app_id,
            ini_path: ini_path.clone(),
            steam_api_path: steam_api_path.clone(),
            steam_api_paths: steam_api_paths.clone(),
            x86_steam_api_paths: x86_steam_api_paths.clone(),
            arch: detection.arch,
            backends_deployed,
            backup_dir: backup_dir.clone(),
            overlay_proxy_path,
        };
        store.upsert(record.clone(), state_path)?;

        Ok(record)
    })();

    match outcome {
        Ok(record) => {
            crate::desk_log_info!(
                "online",
                "sm=uco2_deploy app={} phase=commit bundle={:?} steam_api_copies={} x86_extra_copies={} overlay_proxy={:?}",
                app_id,
                record.bundle_version,
                record.steam_api_paths.len(),
                record.x86_steam_api_paths.len(),
                record.overlay_proxy_path
            );
            Ok(record)
        }
        // A first enable from a clean tree is rolled back: the game must not be
        // left without its original steam_api.dll. A refresh keeps the previous
        // deployment, and a tree that already had a manual UCO2 install keeps
        // its files: disabling either would cost a working setup.
        Err(error) if !already_enabled && !preexisting_uco2 => {
            crate::desk_log_warn!(
                "online",
                "sm=uco2_deploy app={} phase=rollback_start err={}",
                app_id,
                error
            );
            match revert::rollback_partial(&journal, &backup_dir) {
                Ok(()) => {
                    revert::cleanup_rolled_back_backup(&backup_dir);
                    crate::desk_log_info!(
                        "online",
                        "sm=uco2_deploy app={} phase=rollback_ok",
                        app_id
                    );
                    Err(format!("{error}. The partial deployment was rolled back."))
                }
                Err(rollback) => {
                    crate::desk_log_warn!(
                        "online",
                        "sm=uco2_deploy app={} phase=rollback_failed rollback_err={}",
                        app_id,
                        rollback
                    );
                    Err(format!(
                        "{error}. Automatic rollback failed: {rollback}. Use Disable online."
                    ))
                }
            }
        }
        Err(error) => {
            crate::desk_log_warn!(
                "online",
                "sm=uco2_deploy app={} phase=failed mode={} err={}",
                app_id,
                mode,
                error
            );
            Err(error)
        }
    }
}

/// Adds `Deployed` only when the path is not already in the journal (refresh).
fn journal_deployed(journal: &mut Journal, path: &Path) {
    let already = journal.entries.iter().any(
        |entry| matches!(entry, JournalEntry::Deployed { path: existing } if existing == path),
    );
    if !already {
        journal.entries.push(JournalEntry::Deployed {
            path: path.to_path_buf(),
        });
    }
}

fn is_tracked_in_journal(journal: &Journal, target: &Path) -> bool {
    journal.entries.iter().any(|entry| match entry {
        JournalEntry::Deployed { path } => path == target,
        JournalEntry::BackedUp { original, .. } => original == target,
    })
}

/// Retires a previously deployed overlay proxy whose path changed (e.g.
/// Unreal migrating from `XINPUT1_3.dll` to `winmm.dll`) or when the user
/// disables the proxy on refresh. Restores any backed-up original file.
fn retire_previous_overlay_proxy(
    previous: &Path,
    backup_dir: &Path,
    journal: &mut Journal,
) -> Result<(), String> {
    if previous.is_file() {
        fs::remove_file(previous)
            .map_err(|e| format!("Remove retired overlay proxy {}: {e}", previous.display()))?;
    }
    journal
        .entries
        .retain(|entry| !matches!(entry, JournalEntry::Deployed { path } if path == previous));

    let mut restored_original = false;
    if let Some(idx) = journal.entries.iter().rposition(
        |entry| matches!(entry, JournalEntry::BackedUp { original, .. } if original == previous),
    ) {
        if let JournalEntry::BackedUp { original, backup } = journal.entries[idx].clone() {
            revert::restore_single_backup(&original, &backup, backup_dir)?;
            journal.entries.remove(idx);
            restored_original = true;
        }
    }
    crate::desk_log_info!(
        "online",
        "sm=uco2_deploy phase=retire_legacy_proxy previous={} restored_original={}",
        previous.display(),
        restored_original
    );
    journal.save(backup_dir)
}

/// Installs the early overlay proxy. Returns the deployed path, if any.
fn deploy_overlay_proxy(
    detection: &DetectionReport,
    bundle: &Uco2Bundle,
    request: &OnlineEnableRequest,
    previous_proxy: Option<&Path>,
    backup_dir: &Path,
    journal: &mut Journal,
) -> Result<Option<PathBuf>, String> {
    let planned_target = if request.deploy_overlay_proxy {
        overlay_target(detection).ok()
    } else {
        None
    };

    if let Some(prev) = previous_proxy {
        let same_target = planned_target
            .as_ref()
            .is_some_and(|target| target.path == prev);
        if !same_target {
            retire_previous_overlay_proxy(prev, backup_dir, journal)?;
        }
    }

    let Some(target) = planned_target else {
        return Ok(None);
    };
    let Some(source) = bundle.overlay_proxy_dll() else {
        return Ok(None);
    };

    if target.path.is_file() {
        let same = fs::read(&target.path)
            .ok()
            .zip(fs::read(&source).ok())
            .map(|(left, right)| left == right)
            .unwrap_or(false);
        if same {
            journal_deployed(journal, &target.path);
            return Ok(Some(target.path));
        }
        let already_backed = journal.entries.iter().any(|entry| {
            matches!(entry, JournalEntry::BackedUp { original, .. } if original == &target.path)
        });
        if !already_backed {
            let backup = unique_backup_path(backup_dir, target.file_name);
            copy_atomic(&target.path, &backup)?;
            fs::remove_file(&target.path).map_err(|e| e.to_string())?;
            journal.entries.push(JournalEntry::BackedUp {
                original: target.path.clone(),
                backup,
            });
        } else if target.path.is_file() {
            fs::remove_file(&target.path).map_err(|e| e.to_string())?;
        }
    }

    if let Some(parent) = target.path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    copy_atomic(&source, &target.path).map_err(|e| {
        format!(
            "Failed to install overlay proxy {} -> {}: {}",
            source.display(),
            target.path.display(),
            e
        )
    })?;
    journal_deployed(journal, &target.path);
    crate::desk_log_info!(
        "online",
        "sm=uco2_deploy phase=overlay_proxy target={} inferred={}",
        target.path.display(),
        target.inferred
    );
    Ok(Some(target.path))
}

/// Plugins required by the detected backends (stable order for tests/UI).
/// `overlay_proxy` is NOT an ABI plugin and does not belong in this list.
pub fn required_plugins(
    detection: &DetectionReport,
    request: &OnlineEnableRequest,
) -> Vec<&'static str> {
    let mut plugins = Vec::new();
    if request.deploy_photon && detection.backends.has_photon() {
        plugins.push("photon_universal");
    }
    if detection.backends.eos && request.deploy_eos_custom {
        plugins.push("EOS_custom");
    }
    if detection.backends.playfab {
        plugins.push("playfab_universal");
    }
    if detection.backends.coherence {
        plugins.push("coherence_universal");
    }
    plugins
}

fn conflict_path(conflict: &Conflict) -> PathBuf {
    match conflict {
        Conflict::ColdClientLoader(p)
        | Conflict::SteamFix(p)
        | Conflict::Ofme(p)
        | Conflict::NamedFixFile(p)
        | Conflict::ProxyDll(p) => p.clone(),
    }
}

/// Unique backup path inside `backup_dir/original/` (never overwrite).
fn unique_backup_path(backup_dir: &Path, base: &str) -> PathBuf {
    let original_dir = backup_dir.join(ORIGINAL_SUBDIR);
    let candidate = original_dir.join(base);
    if !candidate.exists() {
        return candidate;
    }
    for index in 1..=999 {
        let candidate = original_dir.join(format!("{base}.{index}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    original_dir.join(format!("{base}.latest"))
}

fn list_plugins_in(plugins_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut plugins: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".dll") {
                Some(name[..name.len() - 4].to_string())
            } else {
                None
            }
        })
        .collect();
    plugins.sort();
    plugins
}
