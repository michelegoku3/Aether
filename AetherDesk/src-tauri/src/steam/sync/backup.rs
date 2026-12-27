//! Steam config backup, restoration, and stale `.old` cleanup helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::bootstrapper::verify_installed_steam_files;
use crate::steam::update_guard::SteamUpdateGuard;

#[derive(Debug, Clone)]
pub struct DowngradeBackup {
    pub dir: PathBuf,
    pub had_steam_cfg: bool,
    pub had_beta_marker: bool,
}

/// Backs up `steam.cfg` and `package/beta` into the temporary work directory
/// before mutating the Steam folder, so no leftover backup folders are created
/// inside `<Steam>`.
pub fn backup_steam_config(
    steam_dir: &Path,
    backup_parent: &Path,
    stamp: &str,
) -> Result<DowngradeBackup, String> {
    let backup_dir = backup_parent.join(format!("backup-{stamp}"));
    fs::create_dir_all(&backup_dir).map_err(|e| {
        format!(
            "Failed to create downgrade backup folder '{}': {e}",
            backup_dir.display()
        )
    })?;

    let cfg_src = steam_dir.join("steam.cfg");
    let had_steam_cfg = cfg_src.is_file();
    if had_steam_cfg {
        fs::copy(&cfg_src, backup_dir.join("steam.cfg"))
            .map_err(|e| format!("Failed to back up steam.cfg: {e}"))?;
    }

    let beta_src = steam_dir.join("package").join("beta");
    let had_beta_marker = beta_src.is_file();
    if had_beta_marker {
        fs::copy(&beta_src, backup_dir.join("beta"))
            .map_err(|e| format!("Failed to back up package/beta: {e}"))?;
    }

    Ok(DowngradeBackup {
        dir: backup_dir,
        had_steam_cfg,
        had_beta_marker,
    })
}

/// Restores `steam.cfg` from a downgrade backup when the bootstrapper fails so
/// a previously blocked installation is never left silently unblocked.
pub fn restore_steam_cfg_if_present(
    steam_dir: &Path,
    backup: &DowngradeBackup,
) -> Result<(), String> {
    if !backup.had_steam_cfg {
        return Ok(());
    }
    let src = backup.dir.join("steam.cfg");
    if !src.is_file() {
        return Ok(());
    }
    fs::copy(&src, steam_dir.join("steam.cfg"))
        .map_err(|e| format!("Failed to restore steam.cfg from backup: {e}"))?;
    Ok(())
}

pub(super) fn utc_backup_stamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let of_day = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096).div_euclid(365);
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2).div_euclid(153);
    let day = doy - (153 * mp + 2).div_euclid(5) + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        of_day / 3_600,
        (of_day % 3_600) / 60,
        of_day % 60
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OldBackupCleanupReport {
    pub removed: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// Removes direct-child `*.old` backups left behind by Steam's non-atomic
/// updater only when the matching live sibling exists with the same file/dir
/// kind and neither entry is a symlink. Never recurses into subdirectories.
pub fn cleanup_stale_steam_old_backups(steam_dir: &Path) -> OldBackupCleanupReport {
    let mut report = OldBackupCleanupReport::default();
    let Ok(entries) = fs::read_dir(steam_dir) else {
        return report;
    };

    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.len() <= 4 || !name[name.len() - 4..].eq_ignore_ascii_case(".old") {
            continue;
        }
        let base_name = &name[..name.len() - 4];
        if base_name.is_empty() {
            continue;
        }

        let entry_path = entry.path();
        let Ok(entry_meta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if entry_meta.file_type().is_symlink() {
            continue;
        }

        let base_path = steam_dir.join(base_name);
        let Ok(base_meta) = fs::symlink_metadata(&base_path) else {
            continue;
        };
        if base_meta.file_type().is_symlink() {
            continue;
        }

        let result = if entry_meta.is_file() && base_meta.is_file() {
            fs::remove_file(&entry_path)
        } else if entry_meta.is_dir() && base_meta.is_dir() {
            fs::remove_dir_all(&entry_path)
        } else {
            continue;
        };

        match result {
            Ok(()) => report.removed.push(name),
            Err(err) => report.failed.push((name, err.to_string())),
        }
    }

    report
}

pub(super) fn log_old_backup_cleanup(
    phase: &str,
    report: &OldBackupCleanupReport,
    log_cat: &'static str,
) {
    if !report.removed.is_empty() {
        crate::desk_log_info!(
            log_cat,
            "{phase}: removed {} stale Steam *.old backup(s): {}",
            report.removed.len(),
            report.removed.join(", ")
        );
    }
    if !report.failed.is_empty() {
        let summary = report
            .failed
            .iter()
            .map(|(name, err)| format!("{name} ({err})"))
            .collect::<Vec<_>>()
            .join(", ");
        crate::desk_log_warn!(
            log_cat,
            "{phase}: could not remove {} stale Steam *.old backup(s): {}",
            report.failed.len(),
            summary
        );
    }
}

pub(super) fn restore_cfg_if_intact(
    steam_dir: &Path,
    backup: &DowngradeBackup,
    context: &str,
    log_cat: &'static str,
) {
    let integrity = verify_installed_steam_files(steam_dir);
    if integrity.is_ok() {
        match restore_steam_cfg_if_present(steam_dir, backup) {
            Ok(()) => {
                if backup.had_steam_cfg {
                    crate::desk_log_info!(
                        log_cat,
                        "{context}: core files intact; restored previous steam.cfg"
                    );
                }
            }
            Err(err) => {
                crate::desk_log_warn!(
                    log_cat,
                    "{context}: failed to restore previous steam.cfg: {err}"
                );
            }
        }
    } else {
        crate::desk_log_warn!(
            log_cat,
            "{context}: core files incomplete ({}); leaving steam.cfg unlocked so Steam can self-repair",
            integrity.missing_or_empty.join(", ")
        );
        let _ = SteamUpdateGuard::new(steam_dir).unblock_updates();
    }
}
