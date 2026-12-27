//! Native Windows x64 Steam client downgrade and pinned-sync engine.
//!
//! Downloads the pinned Valve client manifest and packages from Valve's CDN,
//! verifies every package's SHA-256 before touching the Steam directory, backs
//! up `steam.cfg` / `package/beta`, serves the verified files over an ephemeral
//! `127.0.0.1:0` HTTP server to `steam.exe -forcesteamupdate`, freezes client
//! updates via [`SteamUpdateGuard`], verifies the resulting build ID, and
//! restarts Steam.

mod backup;
mod bootstrapper;
mod download;
mod local_server;
mod manifest;

pub(crate) use bootstrapper::require_stable_channel;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::steam::resolve::resolve_steam_path;
use crate::steam::update_advisory::{
    detect_local_steam_build, detect_local_steam_channel, has_valid_manifest_url,
    resolve_remote_policy,
};
use crate::steam::update_guard::SteamUpdateGuard;
use backup::{
    backup_steam_config, cleanup_stale_steam_old_backups, log_old_backup_cleanup,
    restore_cfg_if_intact, restore_steam_cfg_if_present, utc_backup_stamp,
};
use bootstrapper::{
    analyze_bootstrap_log_delta, decide_post_sync_action, read_bootstrap_log_delta,
    run_bootstrapper_blocking, snapshot_bootstrap_log_offset, verify_installed_steam_files,
    PostSyncDecision, BOOTSTRAP_LOG_MAX_DELTA_BYTES, REQUIRED_STEAM_CORE_FILES,
};
use download::download_and_verify_packages;
use local_server::LocalPackageServer;
use manifest::{parse_client_manifest, MANIFEST_FILE_NAME};

pub const STEAM_DOWNGRADE_PROGRESS_EVENT: &str = "steam-downgrade://progress";

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(30);
const STEAM_RUNNING_REFUSE_ERROR: &str =
    "Steam is currently running. Close Steam completely before downgrading the Steam client.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteamDowngradePhase {
    FetchingManifest,
    Downloading,
    ClosingSteam,
    Applying,
    Verifying,
    Restarting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamDowngradeProgress {
    pub phase: SteamDowngradePhase,
    pub completed_packages: usize,
    pub total_packages: usize,
    pub target_build: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteamSyncDirection {
    Update,
    Downgrade,
    Sync,
}

impl SteamSyncDirection {
    pub fn from_builds(local: Option<u64>, target: u64) -> Self {
        match local {
            Some(b) if b < target => Self::Update,
            Some(b) if b > target => Self::Downgrade,
            _ => Self::Sync,
        }
    }

    pub const fn log_category(self) -> &'static str {
        match self {
            Self::Update => "steam_update",
            Self::Downgrade => "steam_downgrade",
            Self::Sync => "steam_sync",
        }
    }

    pub const fn noun(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Downgrade => "downgrade",
            Self::Sync => "sync",
        }
    }

    pub const fn past_tense(self) -> &'static str {
        match self {
            Self::Update => "updated",
            Self::Downgrade => "downgraded",
            Self::Sync => "synced",
        }
    }
}

/// Returns `true` while a Steam client update/downgrade sync is active.
#[cfg(test)]
pub fn is_in_progress() -> bool {
    crate::core::op_gate::is_active(crate::core::op_gate::GlobalOp::SteamSync)
}

/// Process-wide mutual exclusion guard preventing concurrent downgrade runs.
#[derive(Debug)]
pub struct DowngradeGuard(#[allow(dead_code)] crate::core::op_gate::GlobalOpGuard<'static>);

impl DowngradeGuard {
    pub fn try_acquire() -> Result<Self, String> {
        crate::core::op_gate::try_acquire(
            crate::core::op_gate::GlobalOp::SteamSync,
            "steam_downgrade",
        )
        .map(Self)
    }
}

struct SyncTarget {
    steam_dir: PathBuf,
    target_build: u64,
    manifest_url: String,
    direction: SteamSyncDirection,
}

async fn resolve_sync_target(steam_path: &str) -> Result<SyncTarget, String> {
    let steam_dir = resolve_steam_path(steam_path).map_err(|e| e.message(steam_path))?;
    let initial_channel = detect_local_steam_channel(&steam_dir);
    let initial_build = detect_local_steam_build(&steam_dir);

    if let Err(err) = require_stable_channel(initial_channel) {
        crate::desk_log_warn!(
            "steam_sync",
            "Refusing pinned Steam client sync (dir='{}', channel={:?}, local_build={:?}): {}",
            steam_dir.display(),
            initial_channel,
            initial_build,
            err
        );
        return Err(err);
    }

    let policy = match resolve_remote_policy(true).await {
        Ok(p) => p,
        Err(err) => {
            crate::desk_log_error!(
                "steam_sync",
                "Failed to resolve remote Steam policy before pinned sync: {}",
                err
            );
            return Err(err);
        }
    };
    let target_build = policy.stable.approved_build;
    if target_build == 0 {
        crate::desk_log_warn!(
            "steam_sync",
            "No approved Stable Steam build is currently published"
        );
        return Err("No approved Stable Steam build is currently published.".to_string());
    }
    let manifest_url = policy
        .stable
        .manifest_url
        .as_deref()
        .map(str::trim)
        .filter(|u| has_valid_manifest_url(Some(u)))
        .ok_or_else(|| {
            "Pinned Steam manifest URL is not available in the remote policy.".to_string()
        })?
        .to_string();

    let direction = SteamSyncDirection::from_builds(initial_build, target_build);
    let log_cat = direction.log_category();
    let noun = direction.noun();

    crate::desk_log_info!(
        log_cat,
        "Starting pinned Steam client {} (dir='{}', channel={:?}, local_build={:?}, target_build={}, elevated={})",
        noun,
        steam_dir.display(),
        initial_channel,
        initial_build,
        target_build,
        crate::core::elevation::is_elevated()
    );
    crate::desk_log_info!(
        log_cat,
        "Resolved {} target: build {} from {}",
        noun,
        target_build,
        manifest_url
    );

    Ok(SyncTarget {
        steam_dir,
        target_build,
        manifest_url,
        direction,
    })
}

async fn fetch_and_stage_packages<F>(
    work_dir: &Path,
    manifest_url: &str,
    target_build: u64,
    progress: Arc<F>,
    noun: &'static str,
    log_cat: &'static str,
) -> Result<(PathBuf, HashMap<String, PathBuf>, usize), String>
where
    F: Fn(SteamDowngradeProgress) + Send + Sync + 'static,
{
    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::FetchingManifest,
        completed_packages: 0,
        total_packages: 0,
        target_build,
    });

    fs::create_dir_all(work_dir).map_err(|e| {
        format!(
            "Failed to create temporary {noun} folder '{}': {e}",
            work_dir.display()
        )
    })?;

    let manifest_client =
        crate::updater::http::update_client_with(MANIFEST_TIMEOUT, MANIFEST_TIMEOUT);
    let manifest_response = manifest_client
        .get(manifest_url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch pinned Steam manifest: {e}"))?;
    if !manifest_response.status().is_success() {
        return Err(format!(
            "Failed to fetch pinned Steam manifest: HTTP {}",
            manifest_response.status().as_u16()
        ));
    }
    let manifest_raw = manifest_response
        .text()
        .await
        .map_err(|e| format!("Failed reading pinned Steam manifest body: {e}"))?;

    let parsed = parse_client_manifest(&manifest_raw, target_build)?;
    let manifest_path = work_dir.join(MANIFEST_FILE_NAME);
    fs::write(&manifest_path, manifest_raw.as_bytes())
        .map_err(|e| format!("Failed saving pinned manifest to temp folder: {e}"))?;

    crate::desk_log_info!(
        log_cat,
        "Pinned manifest verified (version={}, packages={})",
        parsed.version,
        parsed.packages.len()
    );

    let total_packages = parsed.packages.len();
    let verified_files =
        download_and_verify_packages(work_dir, parsed.packages, target_build, progress, log_cat)
            .await?;

    crate::desk_log_info!(
        log_cat,
        "All {} packages verified via SHA-256. Proceeding to close Steam.",
        verified_files.len()
    );

    Ok((manifest_path, verified_files, total_packages))
}

#[allow(clippy::too_many_arguments)]
async fn prepare_and_run_bootstrapper<F>(
    steam_dir: &Path,
    work_dir: &Path,
    manifest_path: PathBuf,
    verified_files: HashMap<String, PathBuf>,
    allow_steam_kill: bool,
    direction: SteamSyncDirection,
    target_build: u64,
    total_packages: usize,
    progress: &F,
) -> Result<(backup::DowngradeBackup, u64), String>
where
    F: Fn(SteamDowngradeProgress) + Send + Sync + 'static,
{
    let log_cat = direction.log_category();
    let noun = direction.noun();

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::ClosingSteam,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    let close_dir = steam_dir.to_path_buf();
    let close_reason = format!("a Steam client {noun}");
    tokio::task::spawn_blocking(move || {
        crate::core::steam_process::ensure_steam_closed_with_message(
            &close_dir,
            allow_steam_kill,
            STEAM_RUNNING_REFUSE_ERROR,
            &close_reason,
        )
    })
    .await
    .map_err(|e| format!("Steam shutdown task failed: {e}"))??;
    crate::core::steam_monitor::mark(false);

    let pre_cleanup = cleanup_stale_steam_old_backups(steam_dir);
    log_old_backup_cleanup("Pre-sync cleanup", &pre_cleanup, log_cat);

    let stamp = utc_backup_stamp();
    let backup = backup_steam_config(steam_dir, work_dir, &stamp)?;
    crate::desk_log_info!(
        log_cat,
        "Backed up Steam config to '{}' (had_steam_cfg={}, had_beta_marker={})",
        backup.dir.display(),
        backup.had_steam_cfg,
        backup.had_beta_marker
    );

    // Remove `steam.cfg` BEFORE running `-forcesteamupdate`, because
    // `BootStrapperInhibitAll=Enable` can prevent the bootstrapper from
    // applying the pinned build.
    let cfg_path = steam_dir.join("steam.cfg");
    if cfg_path.is_file() {
        fs::remove_file(&cfg_path)
            .map_err(|e| format!("Failed to remove steam.cfg before {noun}: {e}"))?;
        crate::desk_log_info!(
            log_cat,
            "Temporarily removed steam.cfg so bootstrapper can apply build {}",
            target_build
        );
    }

    let server = LocalPackageServer::start(manifest_path, verified_files, log_cat).await?;
    let port = server.port();

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::Applying,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    let bootstrap_log_offset = snapshot_bootstrap_log_offset(steam_dir);
    crate::desk_log_info!(
        log_cat,
        "Captured bootstrap_log.txt baseline offset={} bytes before launching bootstrapper",
        bootstrap_log_offset
    );

    let run_dir = steam_dir.to_path_buf();
    let bootstrapper_result =
        tokio::task::spawn_blocking(move || run_bootstrapper_blocking(&run_dir, port, direction))
            .await
            .map_err(|e| format!("Steam bootstrapper task failed: {e}"))
            .and_then(|inner| inner);

    server.shutdown();

    if let Err(err) = bootstrapper_result {
        crate::desk_log_error!(log_cat, "Bootstrapper failed: {}", err);
        restore_cfg_if_intact(steam_dir, &backup, "Bootstrapper error", log_cat);
        return Err(err);
    }

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::Verifying,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    // Wait for any relaunched bootstrapper/helper process to exit cleanly
    // before reading logs, checking files, or modifying `steam.cfg`.
    let settle_dir = steam_dir.to_path_buf();
    let settle_result = tokio::task::spawn_blocking(move || {
        crate::core::steam_process::settle_steam_after_bootstrapper(&settle_dir)
    })
    .await
    .map_err(|e| format!("Steam settle task failed: {e}"))
    .and_then(|inner| inner);
    if let Err(err) = settle_result {
        crate::desk_log_error!(log_cat, "Post-bootstrapper settle failed: {}", err);
        restore_cfg_if_intact(
            steam_dir,
            &backup,
            "Post-bootstrapper settle error",
            log_cat,
        );
        return Err(err);
    }

    Ok((backup, bootstrap_log_offset))
}

#[allow(clippy::too_many_arguments)]
async fn verify_and_finalize_sync<F>(
    steam_dir: &Path,
    work_dir: &Path,
    backup: &backup::DowngradeBackup,
    bootstrap_log_offset: u64,
    direction: SteamSyncDirection,
    target_build: u64,
    total_packages: usize,
    progress: &F,
) -> Result<String, String>
where
    F: Fn(SteamDowngradeProgress) + Send + Sync + 'static,
{
    let log_cat = direction.log_category();
    let noun = direction.noun();

    let bootstrap_delta = read_bootstrap_log_delta(
        steam_dir,
        bootstrap_log_offset,
        BOOTSTRAP_LOG_MAX_DELTA_BYTES,
    );
    let bootstrap_report = analyze_bootstrap_log_delta(&bootstrap_delta);
    crate::desk_log_info!(
        log_cat,
        "bootstrap_log delta summary: bytes={}, non_atomic_fallback={}, update_complete={}, commit_failed={}, commit_failed_detail={:?}, verify_mismatch={:?}, cleanup_warnings={}",
        bootstrap_delta.len(),
        bootstrap_report.non_atomic_fallback,
        bootstrap_report.update_complete,
        bootstrap_report.commit_failed,
        bootstrap_report.commit_failed_detail,
        bootstrap_report.verify_mismatch,
        bootstrap_report.cleanup_warnings.len()
    );
    for warning in &bootstrap_report.cleanup_warnings {
        crate::desk_log_warn!(log_cat, "bootstrap_log cleanup warning: {}", warning);
    }

    let post_cleanup = cleanup_stale_steam_old_backups(steam_dir);
    log_old_backup_cleanup("Post-sync cleanup", &post_cleanup, log_cat);

    let integrity = verify_installed_steam_files(steam_dir);
    crate::desk_log_info!(
        log_cat,
        "Post-sync core file check: checked={}, ok={}, missing_or_empty={:?}",
        REQUIRED_STEAM_CORE_FILES.len(),
        integrity.is_ok(),
        integrity.missing_or_empty
    );

    let resulting_build = detect_local_steam_build(steam_dir);
    crate::desk_log_info!(
        log_cat,
        "Post-{noun} build check: expected={}, detected={:?}",
        target_build,
        resulting_build
    );

    match decide_post_sync_action(
        direction,
        target_build,
        resulting_build,
        &integrity,
        &bootstrap_report,
    ) {
        PostSyncDecision::CommitAndFreeze => {
            crate::desk_log_info!(
                log_cat,
                "Post-sync decision: CommitAndFreeze (build={}, core_files=ok)",
                target_build
            );
        }
        PostSyncDecision::AbortRestoreSteamCfg { reason } => {
            crate::desk_log_error!(
                log_cat,
                "Post-sync decision: AbortRestoreSteamCfg ({})",
                reason
            );
            if let Err(err) = restore_steam_cfg_if_present(steam_dir, backup) {
                crate::desk_log_warn!(log_cat, "Failed to restore previous steam.cfg: {}", err);
            } else if backup.had_steam_cfg {
                crate::desk_log_info!(log_cat, "Restored previous steam.cfg");
            }
            return Err(reason);
        }
        PostSyncDecision::AbortLeaveUnlocked { reason } => {
            crate::desk_log_error!(
                log_cat,
                "Post-sync decision: AbortLeaveUnlocked ({})",
                reason
            );
            match SteamUpdateGuard::new(steam_dir).unblock_updates() {
                Ok(()) => crate::desk_log_warn!(
                    log_cat,
                    "Intentionally left steam.cfg unlocked (not restored) so Steam can self-repair on next launch"
                ),
                Err(err) => crate::desk_log_warn!(
                    log_cat,
                    "Could not remove steam.cfg while leaving Steam unlocked: {}",
                    err
                ),
            }
            return Err(reason);
        }
    }

    SteamUpdateGuard::new(steam_dir).block_updates()?;
    crate::desk_log_info!(
        log_cat,
        "Froze Steam updates via steam.cfg (BootStrapperInhibitAll=Enable + BootStrapperForceSelfUpdate=Disable)"
    );

    if let Err(err) = fs::remove_dir_all(work_dir) {
        crate::desk_log_warn!(
            log_cat,
            "Could not clean up temporary {noun} cache '{}': {}",
            work_dir.display(),
            err
        );
    }

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::Restarting,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    let action = direction.past_tense();
    let spawn_dir = steam_dir.to_path_buf();
    let spawned =
        tokio::task::spawn_blocking(move || crate::core::steam_process::spawn_steam(&spawn_dir))
            .await
            .map_err(|e| format!("Steam restart task failed: {e}"))??;
    crate::core::steam_monitor::mark(true);
    crate::desk_log_info!(
        log_cat,
        "Steam {} to build {}; relaunched '{}'",
        action,
        target_build,
        spawned.display()
    );

    Ok(format!("Steam {action} to build {target_build}"))
}

/// Runs the end-to-end native Steam client update/downgrade to the approved
/// Stable build published in `MigoReleases/state/steam_update.json`.
pub async fn run_steam_downgrade<F>(
    steam_path: &str,
    allow_steam_kill: bool,
    on_progress: F,
) -> Result<String, String>
where
    F: Fn(SteamDowngradeProgress) + Send + Sync + 'static,
{
    let _guard = DowngradeGuard::try_acquire()?;
    let progress = Arc::new(on_progress);
    let target = resolve_sync_target(steam_path).await?;
    let log_cat = target.direction.log_category();
    let noun = target.direction.noun();
    let work_dir =
        std::env::temp_dir().join(format!("aether-steam-downgrade-{}", target.target_build));

    let (manifest_path, verified_files, total_packages) = fetch_and_stage_packages(
        &work_dir,
        &target.manifest_url,
        target.target_build,
        Arc::clone(&progress),
        noun,
        log_cat,
    )
    .await?;

    let (backup, bootstrap_log_offset) = prepare_and_run_bootstrapper(
        &target.steam_dir,
        &work_dir,
        manifest_path,
        verified_files,
        allow_steam_kill,
        target.direction,
        target.target_build,
        total_packages,
        progress.as_ref(),
    )
    .await?;

    verify_and_finalize_sync(
        &target.steam_dir,
        &work_dir,
        &backup,
        bootstrap_log_offset,
        target.direction,
        target.target_build,
        total_packages,
        progress.as_ref(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::bootstrapper::{BootstrapLogReport, SteamInstallIntegrity};
    use super::manifest::sha256_file_hex;
    use super::*;
    use crate::steam::update_advisory::SteamChannel;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const SAMPLE_SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SAMPLE_SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn sample_manifest() -> String {
        format!(
            "\"win64\"\n{{\n\t\"version\"\t\t\"1794536281\"\n\t\"bins_win64\"\n\t{{\n\t\t\"file\"\t\t\"bins_win64.zip\"\n\t\t\"sha2\"\t\t\"0000000000000000000000000000000000000000000000000000000000000000\"\n\t\t\"zipvz\"\t\t\"bins_win64.zip.vz.abc\"\n\t\t\"sha2vz\"\t\t\"{SAMPLE_SHA_A}\"\n\t}}\n\t\"raw_pkg\"\n\t{{\n\t\t\"file\"\t\t\"raw_pkg.zip\"\n\t\t\"sha2\"\t\t\"{SAMPLE_SHA_B}\"\n\t}}\n}}\n"
        )
    }

    #[test]
    fn parse_client_manifest_extracts_zipvz_and_file_entries() {
        let parsed = parse_client_manifest(&sample_manifest(), 1794536281).expect("parse manifest");
        assert_eq!(parsed.version, 1794536281);
        assert_eq!(parsed.packages.len(), 2);
        assert_eq!(parsed.packages[0].name, "bins_win64.zip.vz.abc");
        assert_eq!(parsed.packages[0].sha256, SAMPLE_SHA_A);
        assert_eq!(parsed.packages[1].name, "raw_pkg.zip");
        assert_eq!(parsed.packages[1].sha256, SAMPLE_SHA_B);
    }

    #[test]
    fn parse_client_manifest_rejects_version_mismatch_and_unsafe_paths() {
        let err = parse_client_manifest(&sample_manifest(), 1799999999).expect_err("wrong version");
        assert!(err.contains("1799999999"));

        let traversal = format!(
            "\"win64\"\n{{\n\t\"version\"\t\t\"1794536281\"\n\t\"evil\"\n\t{{\n\t\t\"file\"\t\t\"../evil.zip\"\n\t\t\"sha2\"\t\t\"{SAMPLE_SHA_A}\"\n\t}}\n}}\n"
        );
        assert!(parse_client_manifest(&traversal, 1794536281).is_err());
    }

    #[test]
    fn sha256_file_hex_computes_expected_digest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("hello.bin");
        fs::write(&file, b"hello").expect("write file");
        let hash = sha256_file_hex(&file).expect("hash");
        assert_eq!(
            hash,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn backup_and_restore_preserves_steam_cfg_and_beta_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = tempfile::tempdir().expect("work tempdir");
        let pkg = dir.path().join("package");
        fs::create_dir_all(&pkg).expect("package");
        fs::write(
            dir.path().join("steam.cfg"),
            "BootStrapperInhibitAll=Enable\n",
        )
        .expect("cfg");
        fs::write(pkg.join("beta"), "publicbeta\n").expect("beta");

        let backup =
            backup_steam_config(dir.path(), work.path(), "20261217-120000").expect("backup");
        assert!(backup.had_steam_cfg);
        assert!(backup.had_beta_marker);
        assert!(backup.dir.starts_with(work.path()));
        assert!(!dir.path().join("downgrade-backup-20261217-120000").exists());
        assert!(backup.dir.join("steam.cfg").is_file());
        assert!(backup.dir.join("beta").is_file());

        fs::remove_file(dir.path().join("steam.cfg")).expect("remove cfg");
        restore_steam_cfg_if_present(dir.path(), &backup).expect("restore");
        assert_eq!(
            fs::read_to_string(dir.path().join("steam.cfg")).expect("read restored"),
            "BootStrapperInhibitAll=Enable\n"
        );
    }

    #[test]
    fn downgrade_guard_prevents_concurrent_runs_and_releases_on_drop() {
        let _serial = crate::core::op_gate::TEST_GLOBAL_OP_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let first = DowngradeGuard::try_acquire().expect("first acquire");
        assert!(DowngradeGuard::try_acquire().is_err());
        drop(first);
        let second = DowngradeGuard::try_acquire().expect("reacquire after drop");
        drop(second);
    }

    #[test]
    fn is_in_progress_reflects_guard_lifecycle() {
        let _serial = crate::core::op_gate::TEST_GLOBAL_OP_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(!is_in_progress());
        let guard = DowngradeGuard::try_acquire().expect("acquire guard");
        assert!(is_in_progress());
        drop(guard);
        assert!(!is_in_progress());
    }

    #[test]
    fn steam_sync_direction_classifies_update_downgrade_and_sync() {
        let update = SteamSyncDirection::from_builds(Some(1700000000), 1794536281);
        assert_eq!(update, SteamSyncDirection::Update);
        assert_eq!(update.log_category(), "steam_update");
        assert_eq!(update.noun(), "update");
        assert_eq!(update.past_tense(), "updated");

        let downgrade = SteamSyncDirection::from_builds(Some(1800000000), 1794536281);
        assert_eq!(downgrade, SteamSyncDirection::Downgrade);
        assert_eq!(downgrade.log_category(), "steam_downgrade");
        assert_eq!(downgrade.noun(), "downgrade");
        assert_eq!(downgrade.past_tense(), "downgraded");

        let same = SteamSyncDirection::from_builds(Some(1794536281), 1794536281);
        assert_eq!(same, SteamSyncDirection::Sync);
        assert_eq!(same.log_category(), "steam_sync");
        assert_eq!(same.noun(), "sync");
        assert_eq!(same.past_tense(), "synced");

        let unknown = SteamSyncDirection::from_builds(None, 1794536281);
        assert_eq!(unknown, SteamSyncDirection::Sync);
        assert_eq!(unknown.log_category(), "steam_sync");
        assert_eq!(unknown.past_tense(), "synced");
    }

    #[test]
    fn decide_post_sync_action_uses_direction_wording_on_build_mismatch() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport::default();

        match decide_post_sync_action(
            SteamSyncDirection::Update,
            1797451042,
            Some(1782866176),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("Steam update did not land on build 1797451042"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1794536281,
            Some(1797451042),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("Steam downgrade did not land on build 1794536281"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }
    }

    #[test]
    fn require_stable_channel_rejects_beta_and_unknown() {
        assert!(require_stable_channel(SteamChannel::Stable).is_ok());
        assert!(require_stable_channel(SteamChannel::Beta).is_err());
        assert!(require_stable_channel(SteamChannel::Unknown).is_err());
    }

    #[test]
    fn verify_installed_steam_files_passes_when_all_core_files_are_non_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("bin")).expect("bin dir");
        for rel in REQUIRED_STEAM_CORE_FILES {
            let mut path = dir.path().to_path_buf();
            for part in rel.split('/') {
                path.push(part);
            }
            fs::write(&path, b"ok").expect("write core file");
        }

        let report = verify_installed_steam_files(dir.path());
        assert!(report.is_ok());
        assert!(report.missing_or_empty.is_empty());
    }

    #[test]
    fn verify_installed_steam_files_reports_missing_and_empty_core_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("bin")).expect("bin dir");
        fs::write(dir.path().join("steam.exe"), b"mz").expect("steam.exe");
        // steamui.dll and bin/x86launcher.exe are missing; steamclient64.dll is empty.
        fs::write(dir.path().join("steamclient64.dll"), b"").expect("empty steamclient64.dll");

        let report = verify_installed_steam_files(dir.path());
        assert!(!report.is_ok());
        assert_eq!(
            report.missing_or_empty,
            vec!["steamui.dll", "steamclient64.dll", "bin/x86launcher.exe"]
        );
    }

    #[test]
    fn analyze_bootstrap_log_delta_detects_clean_update() {
        let delta = "\
[2026-12-18 09:50:22] Installing update...\n\
[2026-12-18 09:50:23] Extracting package...\n\
[2026-12-18 09:50:29] Cleaning up...\n\
[2026-12-18 09:50:29] Update complete, launching Steam...\n\
[2026-12-18 09:50:29] Shutdown\n";

        let report = analyze_bootstrap_log_delta(delta);
        assert!(!report.non_atomic_fallback);
        assert!(!report.commit_failed);
        assert!(report.commit_failed_detail.is_none());
        assert!(report.verify_mismatch.is_none());
        assert!(report.cleanup_warnings.is_empty());
        assert!(report.update_complete);
    }

    #[test]
    fn analyze_bootstrap_log_delta_detects_non_atomic_fallback_and_cleanup_warnings() {
        let delta = "\
[2026-12-18 09:50:28] Bad NTFS transaction canary detected, using non-atomic replacement\n\
[2026-12-18 09:50:28] Installing update...\n\
[2026-12-18 09:50:28] Could not remove backup file (5): ./crashhandler64.dll.old\n\
[2026-12-18 09:50:29] Could not remove backup file (5): ./steam.exe.old\n\
[2026-12-18 09:50:29] Failed to clean up after update, continuing...\n\
[2026-12-18 09:50:29] Update complete, launching Steam...\n";

        let report = analyze_bootstrap_log_delta(delta);
        assert!(report.non_atomic_fallback);
        assert!(!report.commit_failed);
        assert!(report.update_complete);
        assert_eq!(report.cleanup_warnings.len(), 3);
        assert!(report.cleanup_warnings[0].contains("crashhandler64.dll.old"));
        assert!(report.cleanup_warnings[1].contains("steam.exe.old"));
        assert!(report.cleanup_warnings[2].contains("Failed to clean up after update"));
    }

    #[test]
    fn analyze_bootstrap_log_delta_detects_commit_failure_and_verify_mismatch() {
        let delta = "\
[2026-12-18 09:52:15] BVerifyInstalledFiles: bin\\x86launcher.exe is -1 bytes, expected 402584\n\
[2026-12-18 09:52:20] Bad NTFS transaction canary detected, using non-atomic replacement\n\
[2026-12-18 09:52:23] BCommitUpdatedFiles: failed to process ./graphics\n\
[2026-12-18 09:52:23] Failed to apply update, reverting...\n\
[2026-12-18 09:52:23] Shutdown\n";

        let report = analyze_bootstrap_log_delta(delta);
        assert!(report.non_atomic_fallback);
        assert!(report.commit_failed);
        assert!(!report.update_complete);
        assert!(report
            .commit_failed_detail
            .as_deref()
            .is_some_and(|s| s.contains("BCommitUpdatedFiles: failed to process ./graphics")));
        assert!(report
            .verify_mismatch
            .as_deref()
            .is_some_and(|s| s.contains("bin\\x86launcher.exe")));
    }

    #[test]
    fn read_bootstrap_log_delta_slices_from_offset_and_handles_truncation_and_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let logs = dir.path().join("logs");
        fs::create_dir_all(&logs).expect("logs dir");
        let log_path = logs.join("bootstrap_log.txt");

        assert_eq!(snapshot_bootstrap_log_offset(dir.path()), 0);
        assert_eq!(read_bootstrap_log_delta(dir.path(), 0, 64), "");

        fs::write(&log_path, "OLD-LINE\n").expect("write old");
        let offset = snapshot_bootstrap_log_offset(dir.path());
        assert_eq!(offset, 9);

        fs::write(&log_path, "OLD-LINE\nNEW-ENTRY\n").expect("append new");
        assert_eq!(
            read_bootstrap_log_delta(dir.path(), offset, 64),
            "NEW-ENTRY\n"
        );

        // Log rotation/truncation: file smaller than previous offset reads tail.
        fs::write(&log_path, "ROTATED\n").expect("rotate");
        assert_eq!(
            read_bootstrap_log_delta(dir.path(), offset, 64),
            "ROTATED\n"
        );

        // Cap: when delta exceeds max_bytes, keep the trailing max_bytes.
        fs::write(&log_path, "0123456789ABCDEF").expect("write long");
        assert_eq!(read_bootstrap_log_delta(dir.path(), 0, 6), "ABCDEF");
    }

    #[test]
    fn cleanup_stale_steam_old_backups_removes_paired_files_and_dirs_only() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Paired file: both exist as files -> .old removed, base kept.
        fs::write(dir.path().join("steam.exe"), b"live").expect("steam.exe");
        fs::write(dir.path().join("steam.exe.old"), b"old").expect("steam.exe.old");

        // Paired directory: both exist as directories -> .old removed, base kept.
        fs::create_dir_all(dir.path().join("graphics")).expect("graphics");
        fs::create_dir_all(dir.path().join("graphics.old")).expect("graphics.old");
        fs::write(dir.path().join("graphics.old").join("stale.tga"), b"x").expect("stale.tga");

        // Orphan .old without base sibling -> preserved.
        fs::write(dir.path().join("orphan.old"), b"keep").expect("orphan.old");

        // Type mismatch: file .old next to directory base -> preserved.
        fs::create_dir_all(dir.path().join("mismatch")).expect("mismatch dir");
        fs::write(dir.path().join("mismatch.old"), b"keep").expect("mismatch.old");

        // Nested .old inside subdirectory (e.g. steamapps) -> untouched.
        fs::create_dir_all(dir.path().join("steamapps")).expect("steamapps");
        fs::write(dir.path().join("steamapps").join("nested"), b"live").expect("nested");
        fs::write(dir.path().join("steamapps").join("nested.old"), b"keep").expect("nested.old");

        let report = cleanup_stale_steam_old_backups(dir.path());
        assert!(report.failed.is_empty());

        let mut removed = report.removed;
        removed.sort();
        assert_eq!(removed, vec!["graphics.old", "steam.exe.old"]);

        assert!(dir.path().join("steam.exe").is_file());
        assert!(!dir.path().join("steam.exe.old").exists());
        assert!(dir.path().join("graphics").is_dir());
        assert!(!dir.path().join("graphics.old").exists());
        assert!(dir.path().join("orphan.old").is_file());
        assert!(dir.path().join("mismatch.old").is_file());
        assert!(dir.path().join("steamapps").join("nested.old").is_file());
    }

    #[test]
    fn decide_post_sync_action_commits_when_build_integrity_and_log_are_clean() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport {
            update_complete: true,
            ..BootstrapLogReport::default()
        };

        assert_eq!(
            decide_post_sync_action(
                SteamSyncDirection::Downgrade,
                1797451042,
                Some(1797451042),
                &integrity,
                &report
            ),
            PostSyncDecision::CommitAndFreeze
        );
    }

    #[test]
    fn decide_post_sync_action_leaves_unlocked_when_core_files_missing_even_if_build_matches() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: vec!["steamui.dll".to_string(), "bin/x86launcher.exe".to_string()],
        };
        let report = BootstrapLogReport {
            non_atomic_fallback: true,
            commit_failed: true,
            commit_failed_detail: Some(
                "BCommitUpdatedFiles: failed to process ./graphics".to_string(),
            ),
            ..BootstrapLogReport::default()
        };

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1797451042),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortLeaveUnlocked { reason } => {
                assert!(reason.contains("steamui.dll"));
                assert!(reason.contains("bin/x86launcher.exe"));
                assert!(reason.contains("BCommitUpdatedFiles: failed to process ./graphics"));
                assert!(reason.contains("steam.cfg"));
            }
            other => panic!("expected AbortLeaveUnlocked, got {other:?}"),
        }
    }

    #[test]
    fn decide_post_sync_action_restores_cfg_when_bootstrapper_reverted_even_if_build_matches() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport {
            non_atomic_fallback: true,
            commit_failed: true,
            commit_failed_detail: Some(
                "BCommitUpdatedFiles: failed to process ./graphics".to_string(),
            ),
            ..BootstrapLogReport::default()
        };

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1797451042),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("BCommitUpdatedFiles: failed to process ./graphics"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }
    }

    #[test]
    fn decide_post_sync_action_restores_cfg_on_build_mismatch_when_files_intact() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport {
            non_atomic_fallback: true,
            ..BootstrapLogReport::default()
        };

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1782866176),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("1797451042"));
                assert!(reason.contains("non-atomic"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }
    }

    #[test]
    fn decide_post_sync_action_leaves_unlocked_on_build_mismatch_when_files_broken() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: vec!["bin/x86launcher.exe".to_string()],
        };
        let report = BootstrapLogReport::default();

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1782866176),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortLeaveUnlocked { reason } => {
                assert!(reason.contains("bin/x86launcher.exe"));
            }
            other => panic!("expected AbortLeaveUnlocked, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn local_package_server_serves_manifest_packages_and_rejects_unknown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manifest_path = dir.path().join("steam_client_win64");
        let pkg_path = dir.path().join("bins_win64.zip.vz.abc");
        fs::write(&manifest_path, b"manifest-body").expect("write manifest");
        fs::write(&pkg_path, b"package-bytes").expect("write pkg");

        let mut allowed = HashMap::new();
        allowed.insert("bins_win64.zip.vz.abc".to_string(), pkg_path);

        let server = LocalPackageServer::start(manifest_path, allowed, "steam_sync")
            .await
            .expect("start server");
        let addr = format!("127.0.0.1:{}", server.port());

        async fn http_req(addr: &str, req: &str) -> String {
            let mut stream = TcpStream::connect(addr).await.expect("connect");
            stream.write_all(req.as_bytes()).await.expect("write");
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).await.expect("read");
            String::from_utf8_lossy(&buf).to_string()
        }

        let res_manifest = http_req(
            &addr,
            "GET /steam_client_win64?t=123 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_manifest.starts_with("HTTP/1.1 200 OK"));
        assert!(res_manifest.ends_with("manifest-body"));

        let res_pkg = http_req(
            &addr,
            "GET /bins_win64.zip.vz.abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_pkg.starts_with("HTTP/1.1 200 OK"));
        assert!(res_pkg.ends_with("package-bytes"));

        let res_head = http_req(
            &addr,
            "HEAD /bins_win64.zip.vz.abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_head.starts_with("HTTP/1.1 200 OK"));
        assert!(res_head.contains("Content-Length: 13"));
        assert!(!res_head.ends_with("package-bytes"));

        let res_missing = http_req(
            &addr,
            "GET /../secret.txt HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_missing.starts_with("HTTP/1.1 404 Not Found"));

        server.shutdown();
    }
}
