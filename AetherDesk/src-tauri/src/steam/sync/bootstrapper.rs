//! Steam bootstrapper invocation, log delta analysis, and post-sync verification.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use super::SteamSyncDirection;
use crate::steam::update_advisory::SteamChannel;

const BOOTSTRAPPER_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const REQUIRED_STEAM_CORE_FILES: [&str; 4] = [
    "steam.exe",
    "steamui.dll",
    "steamclient64.dll",
    "bin/x86launcher.exe",
];
pub(super) const BOOTSTRAP_LOG_MAX_DELTA_BYTES: u64 = 64 * 1024;
const MAX_CLEANUP_WARNINGS: usize = 8;
const MAX_LOG_DETAIL_CHARS: usize = 200;

pub(super) fn run_bootstrapper_blocking(
    steam_dir: &Path,
    port: u16,
    direction: SteamSyncDirection,
) -> Result<i32, String> {
    let log_cat = direction.log_category();
    let noun = direction.noun();
    let steam_exe = steam_dir.join("steam.exe");
    let override_url = format!("http://127.0.0.1:{port}");
    crate::desk_log_info!(
        log_cat,
        "Launching Steam bootstrapper: '{}' -forcesteamupdate -forcepackagedownload -overridepackageurl {} -exitsteam",
        steam_exe.display(),
        override_url
    );

    let mut child = Command::new(&steam_exe)
        .args([
            "-forcesteamupdate",
            "-forcepackagedownload",
            "-overridepackageurl",
            &override_url,
            "-exitsteam",
        ])
        .current_dir(steam_dir)
        .spawn()
        .map_err(|e| format!("Failed to start steam.exe for {noun}: {e}"))?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                crate::desk_log_info!(
                    log_cat,
                    "Steam bootstrapper exited after {:.1}s with exit code {}",
                    started.elapsed().as_secs_f32(),
                    code
                );
                return Ok(code);
            }
            Ok(None) => {
                if started.elapsed() >= BOOTSTRAPPER_TIMEOUT {
                    crate::desk_log_error!(
                        log_cat,
                        "Steam bootstrapper timed out after {}s; terminating process",
                        BOOTSTRAPPER_TIMEOUT.as_secs()
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "Steam {noun} timed out after {} seconds.",
                        BOOTSTRAPPER_TIMEOUT.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(400));
            }
            Err(err) => {
                return Err(format!(
                    "Failed while waiting for Steam bootstrapper: {err}"
                ));
            }
        }
    }
}

/// Pinned sync only runs on the Stable channel; Beta installations are never
/// altered by AetherDesk.
pub(crate) fn require_stable_channel(channel: SteamChannel) -> Result<(), String> {
    match channel {
        SteamChannel::Stable => Ok(()),
        SteamChannel::Beta => Err(
            "Steam is on the Beta channel. Switch to Stable in Steam settings before updating or downgrading."
                .to_string(),
        ),
        SteamChannel::Unknown => Err(
            "Could not verify the Steam client channel. Ensure Steam is on the Stable channel and try again."
                .to_string(),
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamInstallIntegrity {
    pub missing_or_empty: Vec<String>,
}

impl SteamInstallIntegrity {
    pub fn is_ok(&self) -> bool {
        self.missing_or_empty.is_empty()
    }
}

/// Checks that the essential Steam client binaries exist as non-empty files.
/// Reading `package/steam_client_win64.manifest` alone can report a target
/// build even when non-atomic replacement left core executables missing.
pub fn verify_installed_steam_files(steam_dir: &Path) -> SteamInstallIntegrity {
    let mut missing_or_empty = Vec::new();
    for rel in REQUIRED_STEAM_CORE_FILES {
        let mut path = steam_dir.to_path_buf();
        for component in rel.split('/') {
            path = path.join(component);
        }
        let ok = fs::metadata(&path)
            .map(|meta| meta.is_file() && meta.len() > 0)
            .unwrap_or(false);
        if !ok {
            missing_or_empty.push(rel.to_string());
        }
    }
    SteamInstallIntegrity { missing_or_empty }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootstrapLogReport {
    pub non_atomic_fallback: bool,
    pub commit_failed: bool,
    pub commit_failed_detail: Option<String>,
    pub verify_mismatch: Option<String>,
    pub cleanup_warnings: Vec<String>,
    pub update_complete: bool,
}

fn truncate_log_detail(line: &str) -> String {
    if line.chars().count() <= MAX_LOG_DETAIL_CHARS {
        return line.to_string();
    }
    let mut out: String = line.chars().take(MAX_LOG_DETAIL_CHARS - 3).collect();
    out.push_str("...");
    out
}

/// Captures the byte length of `<steam_dir>/logs/bootstrap_log.txt` before
/// running the bootstrapper so post-sync diagnostics only inspect new lines.
pub fn snapshot_bootstrap_log_offset(steam_dir: &Path) -> u64 {
    let path = steam_dir.join("logs").join("bootstrap_log.txt");
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Reads the bounded tail appended to `bootstrap_log.txt` since `start_offset`.
/// If the file rotated or truncated below `start_offset`, reads from the tail.
pub fn read_bootstrap_log_delta(steam_dir: &Path, start_offset: u64, max_bytes: u64) -> String {
    let path = steam_dir.join("logs").join("bootstrap_log.txt");
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    if len == 0 || max_bytes == 0 {
        return String::new();
    }

    let seek_pos = if len < start_offset || len.saturating_sub(start_offset) > max_bytes {
        len.saturating_sub(max_bytes)
    } else {
        start_offset
    };

    if file.seek(SeekFrom::Start(seek_pos)).is_err() {
        return String::new();
    }

    let mut buf = Vec::new();
    if file.take(max_bytes).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Extracts bootstrapper health signals from a `bootstrap_log.txt` delta.
pub fn analyze_bootstrap_log_delta(delta: &str) -> BootstrapLogReport {
    let mut report = BootstrapLogReport::default();

    for raw_line in delta.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.contains("Bad NTFS transaction canary detected")
            || line.contains("using non-atomic replacement")
        {
            report.non_atomic_fallback = true;
        }
        if line.contains("BCommitUpdatedFiles: failed") {
            report.commit_failed = true;
            if report.commit_failed_detail.is_none() {
                report.commit_failed_detail = Some(truncate_log_detail(line));
            }
        }
        if line.contains("Failed to apply update, reverting") {
            report.commit_failed = true;
            if report.commit_failed_detail.is_none() {
                report.commit_failed_detail = Some(truncate_log_detail(line));
            }
        }
        if line.contains("BVerifyInstalledFiles:") && report.verify_mismatch.is_none() {
            report.verify_mismatch = Some(truncate_log_detail(line));
        }
        if (line.contains("Could not remove backup file")
            || line.contains("Failed to clean up after update"))
            && report.cleanup_warnings.len() < MAX_CLEANUP_WARNINGS
        {
            report.cleanup_warnings.push(truncate_log_detail(line));
        }
        if line.contains("Update complete") {
            report.update_complete = true;
        }
    }

    report
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostSyncDecision {
    CommitAndFreeze,
    AbortRestoreSteamCfg { reason: String },
    AbortLeaveUnlocked { reason: String },
}

/// Explicit state machine deciding whether to freeze `steam.cfg`, restore the
/// previous `steam.cfg`, or leave updates unlocked so Steam can self-repair.
/// Missing or empty core binaries take priority over the manifest build ID
/// because freezing `steam.cfg` over a broken install disables Steam's own
/// verifier on subsequent launches.
pub fn decide_post_sync_action(
    direction: SteamSyncDirection,
    expected_build: u64,
    detected_build: Option<u64>,
    integrity: &SteamInstallIntegrity,
    bootstrap_report: &BootstrapLogReport,
) -> PostSyncDecision {
    let noun = direction.noun();
    if !integrity.is_ok() {
        let missing = integrity.missing_or_empty.join(", ");
        let detail = bootstrap_report
            .commit_failed_detail
            .as_deref()
            .map(|line| format!(" Bootstrapper detail: {line}."))
            .unwrap_or_default();
        return PostSyncDecision::AbortLeaveUnlocked {
            reason: format!(
                "Steam {noun} left core files missing or empty ({missing}).{detail} steam.cfg was left unlocked so Steam can self-repair on the next launch. If it fails again, run steam.exe as Administrator or delete the Steam 'package' folder."
            ),
        };
    }

    if bootstrap_report.commit_failed {
        let detail = bootstrap_report
            .commit_failed_detail
            .as_deref()
            .unwrap_or("Failed to apply update, reverting");
        return PostSyncDecision::AbortRestoreSteamCfg {
            reason: format!(
                "Steam bootstrapper failed to commit the {noun} ({detail}). Try running as Administrator, check antivirus exclusions for the Steam folder, or delete the Steam 'package' folder and retry."
            ),
        };
    }

    if detected_build != Some(expected_build) {
        let note = if bootstrap_report.non_atomic_fallback {
            " (Steam fell back to non-atomic replacement.)"
        } else {
            ""
        };
        return PostSyncDecision::AbortRestoreSteamCfg {
            reason: format!(
                "Steam {noun} did not land on build {expected_build} (detected: {:?}).{note} Check the Logs tab for details.",
                detected_build
            ),
        };
    }

    PostSyncDecision::CommitAndFreeze
}
